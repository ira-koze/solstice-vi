// Fused HDR color sanitizer + zero-extra-dispatch AMD FSR reactive mask generator (src/render/fsr.rs):
// 1. Replaces NaN, +/-Inf, and negative radiance values with 0.0 (preserving valid finite values
//    bit-for-bit up to 65000.0) so stray shader NaNs never spread across FSR temporal history.
// 2. Simultaneously outputs an R8_UNORM FSR reactive mask (u1 -> Picture::textures[4] / reactive[0xD8])
//    from RAGE's live water surface/depth, glass layer, isolated specular sparks, and scrubbed NaNs,
//    keeping opaque surfaces at exact 0.0 so FSR 4.1.2 / 3.1.6 temporal AA stays rock-solid.
//
//   dxc -T cs_6_0 -E main -O3 -Fo fsr_clean_reactive.dxil fsr_clean_reactive.hlsl
cbuffer Constants : register(b0) {
    uint width;
    uint height;
    // Bit 0: valid water surface + water depth bound (t2, t3)
    // Bit 1: valid glass layer bound (t4)
    // Bit 2: enable isolated specular spark / firefly detection
    // Bit 3: scene depth uses inverted-Z (nearer is larger, true in RAGE)
    uint flags;
    float water_rough_bias;
    float strength;
};

Texture2D<float4> color_in : register(t0);
Texture2D<float> depth_in : register(t1);
Texture2D<float4> water_surface_in : register(t2);
Texture2D<float> water_depth_in : register(t3);
Texture2D<uint2> glass_layer_in : register(t4);

RWTexture2D<float4> color_out : register(u0);
RWTexture2D<unorm float> reactive_out : register(u1);

static const uint FLAG_HAS_WATER = 1u << 0;
static const uint FLAG_HAS_GLASS = 1u << 1;
static const uint FLAG_HAS_SPARK = 1u << 2;
static const uint FLAG_DEPTH_INVERTED = 1u << 3;

// Isolated specular spark thresholds (matching rr_light.hlsl proven RAGE HDR radiance scale).
static const float SPARK_MIN = 4.0;
static const float SPARK_FULL = 12.0;

bool is_finite_f32(float v) {
    // Explicit IEEE-754 exponent check so compiler fast-math never optimizes away NaN/Inf detection.
    return (asuint(v) & 0x7f800000u) != 0x7f800000u;
}

float clean_channel(float v) {
    return is_finite_f32(v) && v > 0.0 ? min(v, 65000.0) : 0.0;
}

float3 clean_rgb(float3 c) {
    return float3(clean_channel(c.r), clean_channel(c.g), clean_channel(c.b));
}

float luma(float3 c) {
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

bool surface_in_front(float surf_depth, float scene_depth, bool inverted) {
    if (!(surf_depth > 0.0)) {
        return false;
    }
    if (inverted) {
        // Inverted-Z: nearer is larger (matches rr_water.hlsl:58 & rr_glass.hlsl:64).
        return surf_depth >= scene_depth * 0.999;
    }
    // Standard Z fallback: nearer is smaller.
    return surf_depth <= scene_depth * 1.001 + 1e-6;
}

float spark_reactive(int2 at, float here) {
    // Fast-path early-out: >98% of pixels have luma <= 4.0 and skip all 8 neighbor reads.
    if (here <= SPARK_MIN) {
        return 0.0;
    }
    float sum = 0.0;
    float count = 0.0;
    [unroll]
    for (int dy = -1; dy <= 1; ++dy) {
        [unroll]
        for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) {
                continue;
            }
            int2 q = at + int2(dx, dy);
            if (q.x < 0 || q.y < 0 || q.x >= int(width) || q.y >= int(height)) {
                continue;
            }
            sum += luma(clean_rgb(color_in.Load(int3(q, 0)).rgb));
            count += 1.0;
        }
    }
    float avg = sum / max(count, 1.0);
    float contrast = saturate((here / max(avg, 0.25) - 2.5) / 1.5);
    return saturate((here - SPARK_MIN) / SPARK_FULL) * 0.75 * contrast;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    float4 raw = color_in.Load(int3(id.xy, 0));
    bool bad_pixel = !is_finite_f32(raw.r) || !is_finite_f32(raw.g) || !is_finite_f32(raw.b);
    float4 clean = float4(
        clean_channel(raw.r),
        clean_channel(raw.g),
        clean_channel(raw.b),
        clean_channel(raw.a)
    );
    color_out[id.xy] = clean;

    float reactive = bad_pixel ? 0.85 : 0.0;
    bool has_water = (flags & FLAG_HAS_WATER) != 0u;
    bool has_glass = (flags & FLAG_HAS_GLASS) != 0u;
    bool inverted = (flags & FLAG_DEPTH_INVERTED) != 0u;

    if (has_water || has_glass) {
        float scene_depth = depth_in.Load(int3(id.xy, 0));
        if (has_water) {
            float4 water = water_surface_in.Load(int3(id.xy, 0));
            float water_depth = water_depth_in.Load(int3(id.xy, 0));
            uint wmask = (uint)round(saturate(water.a) * 255.0) & 63u;
            if (any(water.rgb) && wmask != 0u && surface_in_front(water_depth, scene_depth, inverted)) {
                float bias = is_finite_f32(water_rough_bias) ? water_rough_bias : 0.0;
                float roughness = saturate(float(wmask) / 63.0 + bias);
                // Smoother mirror-like water has stronger un-vectored reflection motion -> 0.55;
                // rougher/foamy water keeps more temporal stability -> 0.35.
                reactive = max(reactive, lerp(0.55, 0.35, roughness));
            }
        }
        if (has_glass) {
            uint2 layer = glass_layer_in.Load(int3(id.xy, 0));
            float glass_depth = asfloat(layer.y);
            if ((layer.x & 0x00ffffffu) != 0u && surface_in_front(glass_depth, scene_depth, inverted)) {
                float roughness = float((layer.x >> 24) & 31u) / 31.0;
                // Mirror-smooth windshields / storefront glass -> 0.60 (kills behind-glass MV ghosting);
                // frosted/dirty glass -> 0.30.
                reactive = max(reactive, lerp(0.60, 0.30, roughness));
            }
        }
    }

    if ((flags & FLAG_HAS_SPARK) != 0u) {
        reactive = max(reactive, spark_reactive(int2(id.xy), luma(clean.rgb)));
    }

    float out_reactive = saturate(reactive * strength);
    if (bad_pixel && strength > 0.0) {
        out_reactive = max(out_reactive, 0.85);
    }
    reactive_out[id.xy] = out_reactive;
}

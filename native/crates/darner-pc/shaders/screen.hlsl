// What the window shows (src/render/screen.rs): the engine's picture, and its interface over it.
//
//   dxc -T vs_6_6 -E corner -Fo screen_corner.dxil screen.hlsl
//   dxc -T ps_6_6 -E texel -Fo screen_texel.dxil screen.hlsl
//   dxc -T ps_6_6 -E pane -Fo screen_pane.dxil screen.hlsl
//
// The interface has a size of its own, and its colours are multiplied by how much they cover. On a screen in HDR the engine makes its picture for
// that (PQ, BT.2020), but not its interface: that is brought there, its white as bright as `white` says (nits).
cbuffer C : register(b0) {
    uint under, over, what;
    float white;
    float2 size;
    // What the light of the picture is multiplied by; 1: it stays as it is.
    float times;
    // How the interface lies on the picture (`Wanted::places` in src/render/laid.rs): how much of its width it takes, in the middle; how large the
    // radar is, 0: it stays where it is; where the radar's left end is.
    float fit, radar, edge;
    // Where the picture begins on the buffer (src/render/canvas.rs); `size` is how large it is there, and black is around it.
    float2 origin;
    // How many of the picture's texels go into a pixel, across and down.
    float by;
    // How much of the height is black, from above and from below, beside the interface.
    float beside;
    // How much lighter its dark parts get, on an ordinary screen (from Darner's planes.rs, GPL-3.0-or-later).
    float lift;
};
SamplerState stretch : register(s0);

static const uint COVERED = 1, UNDER_IS_PLAIN = 2, OVER_IS_PLAIN = 4;

float4 corner(uint i : SV_VertexID) : SV_Position {
    return float4(float2(i & 1, i >> 1) * 4.0 - 1.0, 0.0, 1.0);
}

float3 pq(float3 nits) {
    float3 p = pow(saturate(nits / 10000.0), 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}

float3 nits_of(float3 c) {
    float3 p = pow(saturate(c), 1.0 / 78.84375);
    return 10000.0 * pow(max(p - 0.8359375, 0.0) / (18.8515625 - 18.6875 * p), 1.0 / 0.1593017578125);
}

float4 brought_nits(float4 c, float white) {
    float covers = saturate(c.a);
    float3 l = pow(saturate(c.rgb / max(covers, 1e-4)), 2.2);
    float3 wide = float3(
        dot(l, float3(0.6274039, 0.3292830, 0.0433131)),
        dot(l, float3(0.0690973, 0.9195404, 0.0113623)),
        dot(l, float3(0.0163914, 0.0880133, 0.8955953)));
    return float4(wide * white * covers, covers);
}

float4 brought(float4 c, float white) {
    float4 n = brought_nits(c, white);
    return float4(pq(n.rgb / max(n.a, 1e-4)) * n.a, n.a);
}

// Triangular-PDF Interleaved Gradient Noise in [-0.48, +0.48] LSB: breaks 10-bit PQ & 8-bit SDR
// shadow banding on transformed frames while keeping exact solid integers & 0.0 / 1.0 endpoints bit-exact.
float tpdf_dither(float2 pos) {
    float r1 = frac(52.9829189 * frac(dot(pos, float2(0.06711056, 0.00583715))));
    float r2 = frac(52.9829189 * frac(dot(pos + float2(7.0, 11.0), float2(0.06711056, 0.00583715))));
    return (r1 + r2 - 1.0) * 0.48;
}

// The radar and what belongs to it lie in this corner of the interface: left of the one, below the other.
// It is widest in a car: a player's picture has its map end at 0.233, and the signs on its frame at 0.242 and from 0.752 down.
static const float2 CORNER = float2(0.25, 0.74);

bool in_corner(float2 p) {
    return p.x >= 0.0 && p.x < CORNER.x && p.y > CORNER.y;
}

// The interface at a place of the picture (0 to 1).
float4 interface_at(Texture2D<float4> laid, float2 p) {
    float2 own = p;
    if (fit != 1.0)
        own.x = (p.x - (1.0 - fit) * 0.5) / fit;
    float4 c = own.x < 0.0 || own.x > 1.0 ? 0.0 : laid.SampleLevel(stretch, own, 0.0);
    if (radar > 0.0) {
        if (in_corner(own))
            c = 0.0;
        float2 by = 1.0 / float2(fit * radar, radar);
        float2 from = float2((p.x - edge) * by.x, 1.0 - (1.0 - p.y) * by.y);
        if (in_corner(from)) {
            // (Smaller than it was drawn: a texel for each quarter of the pixel.)
            float2 q = 0.25 * by / size;
            float4 r = laid.SampleLevel(stretch, from + q, 0.0) + laid.SampleLevel(stretch, from - q, 0.0)
                + laid.SampleLevel(stretch, from + float2(q.x, -q.y), 0.0) + laid.SampleLevel(stretch, from + float2(-q.x, q.y), 0.0);
            r *= 0.25;
            c = r + c * (1.0 - r.a);
        }
    }
    return c;
}

// What is on the picture under a pixel that takes several of its texels: their mean, each as much as is under the pixel, as light.
float3 mean(Texture2D<float4> picture, float2 p, bool bright) {
    float2 first = (p - 0.5) * by, last = first + by;
    float2 most = size * by - 1.0;
    float3 sum = 0.0;
    float parts = 0.0;
    for (float y = floor(first.y); y < last.y; y++) {
        for (float x = floor(first.x); x < last.x; x++) {
            float2 t = float2(x, y);
            float2 there = min(last, t + 1.0) - max(first, t);
            float part = max(there.x, 0.0) * max(there.y, 0.0);
            float3 c = picture.Load(int3(clamp(t, 0.0, most), 0)).rgb;
            sum += part * (bright ? nits_of(c) : pow(max(c, 0.0), 2.2));
            parts += part;
        }
    }
    sum /= max(parts, 1e-6);
    return bright ? pq(sum) : pow(sum, 1.0 / 2.2);
}

float4 texel(float4 pixel : SV_Position) : SV_Target {
    float2 at = pixel.xy - origin;
    if (any(at < 0.0) || any(at >= size))
        return float4(0.0, 0.0, 0.0, 1.0);
    Texture2D<float4> picture = ResourceDescriptorHeap[under];
    bool in_bars = (what & COVERED) != 0
        && abs(at.x / size.x - 0.5) * 2.0 > fit - 4.0 / size.x
        && min(at.y, size.y - at.y) < beside * size.y;

    if (white > 0.0) {
        // HDR10 (PQ, BT.2020): keep untouched PQ passthrough bit-exact; whenever exposure, supersampling,
        // SDR-to-HDR conversion, or HUD compositing runs, perform all math in linear BT.2020 nits and
        // encode PQ once at output. Apply sub-LSB TPDF dithering on continuous transforms (exposure,
        // supersampling, translucent HUD blends), leaving opaque 8-bit SDR HUD colors chromaticity-exact.
        bool touched = false;
        bool dither = false;
        float3 pq_c = 0.0;
        float3 nits_c = 0.0;
        if (by == 1.0 && !(what & UNDER_IS_PLAIN)) {
            pq_c = picture.Load(int3(at, 0)).rgb;
            if (times != 1.0) {
                nits_c = nits_of(pq_c) * times;
                touched = true;
                dither = true;
            }
        } else {
            if (what & UNDER_IS_PLAIN) {
                float3 raw = by == 1.0 ? picture.Load(int3(at, 0)).rgb : mean(picture, at, false);
                nits_c = brought_nits(float4(raw, 1.0), white).rgb;
            } else {
                nits_c = nits_of(mean(picture, at, true));
            }
            if (times != 1.0)
                nits_c *= times;
            touched = true;
            dither = by != 1.0 || times != 1.0;
        }
        if (what & COVERED) {
            Texture2D<float4> laid = ResourceDescriptorHeap[over];
            if (in_bars) {
                pq_c = 0.0;
                nits_c = 0.0;
                touched = true;
                dither = false;
            }
            float4 i = interface_at(laid, at / size);
            if (i.a > 0.0) {
                if (!touched)
                    nits_c = nits_of(pq_c);
                float4 ui;
                if (what & OVER_IS_PLAIN) {
                    ui = brought_nits(i, white);
                } else {
                    float covers = saturate(i.a);
                    ui = float4(nits_of(i.rgb / max(covers, 1e-4)) * covers, covers);
                }
                if (ui.a >= 0.999) {
                    nits_c = ui.rgb;
                    dither = false;
                } else {
                    nits_c = nits_c * (1.0 - ui.a) + ui.rgb;
                    dither = true;
                }
                touched = true;
            }
        }
        if (!touched)
            return float4(pq_c, 1.0);
        float3 out_pq = pq(nits_c);
        if (dither)
            out_pq = saturate(out_pq + tpdf_dither(pixel.xy) / 1023.0);
        return float4(out_pq, 1.0);
    }

    // SDR path: keep untouched passthrough & opaque HUD pixels bit-exact; apply TPDF dithering when
    // exposure, shadow lift, supersampling, or translucent HUD blending transforms the pixel.
    bool touched = by != 1.0 || times != 1.0 || lift > 0.0;
    float3 c = by == 1.0 ? picture.Load(int3(at, 0)).rgb : mean(picture, at, false);
    if (times != 1.0)
        c = pow(saturate(pow(max(c, 0.0), 2.2) * times), 1.0 / 2.2);
    if (lift > 0.0) {
        float dark = saturate(1.0 - 2.0 * max(c.r, max(c.g, c.b)));
        c += lift * dark * dark;
    }
    if (what & COVERED) {
        Texture2D<float4> laid = ResourceDescriptorHeap[over];
        if (in_bars) {
            c = 0.0;
            touched = false;
        }
        float4 i = interface_at(laid, at / size);
        if (i.a >= 0.999) {
            c = i.rgb;
            touched = false;
        } else if (i.a > 0.0) {
            c = c * (1.0 - i.a) + i.rgb;
            touched = true;
        }
    }
    if (touched)
        c = saturate(c + tpdf_dither(pixel.xy) / 255.0);
    return float4(c, 1.0);
}

// A panel of ours over it, texel for texel: from where it begins on, row by row, blue in the lowest byte.
//
// This runs for pixels beside the panel as well: they are drawn four at a time, and at its edge some of the four lie outside. Nobody sees what
// comes of them, but they read too, and the card does not know how long the buffer is.
cbuffer P : register(b0) {
    uint2 begins, extent;
    float nits;
};
ByteAddressBuffer sheet : register(t0);

float4 pane(float4 at : SV_Position) : SV_Target {
    uint2 p = min(uint2(at.xy) - begins, extent - 1);
    uint c = sheet.Load(4 * (p.y * extent.x + p.x));
    float4 t = float4(c >> 16 & 255, c >> 8 & 255, c & 255, c >> 24) / 255.0;
    return nits > 0.0 ? brought(t, nits) : t;
}

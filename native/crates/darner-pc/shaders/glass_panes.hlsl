// Two panes of glass as good as in one place get the same direction (src/render/panes.rs).
// Ported from Macko/hustler-amd `0ca8b35` (GPL-3.0-or-later).
//
// Compile (Windows SDK 10.0.26100, with dxil.dll beside dxc.exe so the result is signed):
//   dxc -T cs_6_0 -E main -Fo glass_panes.dxil glass_panes.hlsl
#define RS "RootConstants(num32BitConstants=2, b0), DescriptorTable(SRV(t0), UAV(u0))"
cbuffer Constants : register(b0) {
    uint2 size;
};
// What was drawn: X the direction in 24 bits, how rough it is and marks in the rest; Y the depth. 0: no glass.
Texture2D<uint2> drawn : register(t0);
RWTexture2D<uint2> evened : register(u0);

float3 direction(uint p) {
    float2 e = float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    return normalize(n);
}

float apart(float3 a, float3 b) {
    float3 d = a - b;
    return dot(d, d);
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    int2 at = int2(id.xy);
    if (any(id.xy >= size)) {
        return;
    }
    static const uint way = 0xffffff;
    // More than the steps the directions are kept in, and 2 degrees at the most.
    static const float least = 0.000001;
    static const float most = 0.0012;
    uint2 own = drawn[at];
    uint2 shown = own;
    if ((own.x & way) != 0u) {
        float3 n = direction(own.x);
        float z = asfloat(own.y);
        // The panes come as a chessboard, or one of them as one pixel in four: in both, the pixels to both sides of this one, above and below it or
        // at two corners are the other pane's. (Over bent glass they turn to the one side and to the other.)
        static const int2 steps[4] = { int2(1, 0), int2(0, 1), int2(1, 1), int2(1, -1) };
        for (int i = 0; i < 4; ++i) {
            int2 step = steps[i];
            if (any(min(at - step, at + step) < 0) || any(max(at - step, at + step) >= int2(size))) {
                continue;
            }
            uint2 a = drawn[at - step];
            uint2 b = drawn[at + step];
            if ((a.x & way) == 0u || (b.x & way) == 0u || abs(asfloat(a.y) - z) > 0.01 * z || abs(asfloat(b.y) - z) > 0.01 * z) {
                continue;
            }
            float3 to = direction(a.x);
            float turned = apart(to, n);
            if (turned < least || turned > most || apart(to, direction(b.x)) > 0.1 * turned) {
                continue;
            }
            // The one of the two that all pixels agree on.
            if (dot(to - n, float3(0.53, 0.61, 0.59)) > 0.0) {
                shown.x = (own.x & ~way) | (a.x & way);
                break;
            }
        }
    }
    evened[at] = shown;
}

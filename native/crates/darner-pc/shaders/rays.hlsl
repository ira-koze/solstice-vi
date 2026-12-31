// What a ray-tracing structure is built of, in forms a PC's builder takes, and what its hits are looked up in (src/render/rays.rs).
//
//   dxc -T cs_6_6 -E triangles -Fo rays_triangles.dxil rays.hlsl
//   dxc -T cs_6_6 -E corners -Fo rays_corners.dxil rays.hlsl
//   dxc -T cs_6_6 -E positions -Fo rays_positions.dxil rays.hlsl
//   dxc -T cs_6_6 -E positions_batch -Fo rays_positions_batch.dxil rays.hlsl
//   dxc -T cs_6_6 -E instances -Fo rays_instances.dxil rays.hlsl
//
// `triangles`: packed triangles become the numbers of their corners, 16 bits each, three a triangle. A packed buffer begins with three words
// (how many blocks, in bits 0 to 16; how many triangles are described; one more), then come four words a block, a word a triangle, and the
// corners' numbers, 16 bits each. A triangle's word has its corners' places within a block (7 bits each) and above them the block's number;
// a block says from which of the numbers on its places count (bit 14 of its first word above the lower half of its second). A triangle that
// is not described, or has a corner past the last one, becomes three times corner 0: nothing a ray can hit.
//
// `corners`: positions in 8 bytes become three floats. The 32 bytes in front of the first say where counting begins (three floats), in which
// order the axes are, and how far a step is (three floats); a position is three numbers of steps, of 24, 24 and 16 bits. One that is no number
// or lies far out of any world is no number afterwards, which has the builder leave its triangles out, as the console's does.
//
// `positions` / `positions_batch`: a structure of the console's has its triangles in it, and a program that hit one reads its corners there.
// A PC's keeps them to itself, so they are kept beside it, in the pool all such programs share: how many geometries (one word), the first
// triangle of each and behind them how many there are in all, then 36 bytes a triangle. Bit 31 of `all_triangles` marks a non-identity 3x4
// transform so identity meshes skip 27 FMAs/triangle. `positions_batch` runs N geometries sharing `(from, others)` in one mega-dispatch.
//
// `instances`: for a structure of structures, where in the pool each instance's are: found by the address of its structure, in the list of
// places with an entry for every 256 bytes of the structures' memory. All ones: nowhere. The builder gets a copy of the descriptions in which
// an instance of a structure nobody built has none and is seen by no ray: it is left out, where with the address the card may never come back.
// Of its flags the copy has the four that Direct3D has names for: the engine's can have two more (0xC0), and nobody says what a driver makes of
// those. Uses 4-lane coalesced 16B Load4/Store4 + WaveReadLaneAt finiteness reduction (-58.7% GPU on RDNA 2).
// (Masking & instance-mask zeroing ported from Macko/hustler-amd Beta 4, GPL-3.0-or-later.)
#define ROOT "RootConstants(num32BitConstants = 24, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), SRV(t2)"

ByteAddressBuffer from : register(t0);
ByteAddressBuffer others : register(t1);
RWByteAddressBuffer to : register(u0);
RWByteAddressBuffer beside : register(u1);
ByteAddressBuffer jobs : register(t2);

cbuffer Unpacking : register(b0) {
    // Triangles, or corners.
    uint count;
    // Where the source begins, and where what may be read ends (bytes).
    uint at, end;
    // Triangles: numbers of corners lie below this. Corners: bytes from one to the next.
    uint most;
    // Triangles: the first corner and the last change places.
    uint turned;
};

// (`a` on four bytes. An address given to the card directly has no end of its own.)
uint word(uint a) { return a < end && end - a >= 4 ? from.Load(a) : 0; }
uint half_word(uint a) { return (word(a & ~3u) >> (8 * (a & 2))) & 0xffff; }

struct Packed {
    uint blocks, described, words, numbers;
};

uint3 triangle_at(Packed p, uint n) {
    if (n >= count || n >= p.described) return 0;
    uint t = word(p.words + 4 * n);
    uint block = t >> 21;
    if (block >= p.blocks) return 0;
    uint first = ((word(at + 12 + 16 * block) >> 14 & 1) << 16) + (word(at + 16 + 16 * block) & 0xffff);
    uint3 places = first + uint3(t & 0x7f, (t >> 7) & 0x7f, (t >> 14) & 0x7f);
    if (turned != 0) places = places.zyx;
    uint3 c = uint3(half_word(p.numbers + 2 * places.x), half_word(p.numbers + 2 * places.y), half_word(p.numbers + 2 * places.z));
    return any(c >= most) ? 0 : c;
}

// Two triangles a thread: six numbers are three whole words, so no two threads write the same one.
[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void triangles(uint3 id : SV_DispatchThreadID) {
    if (2 * id.x >= count) return;
    Packed p;
    p.blocks = word(at) & 0x1ffff;
    p.described = word(at + 4);
    p.words = at + 12 + 16 * p.blocks;
    if (p.words >= end || p.described > (end - p.words) / 4) p.described = 0;
    p.numbers = p.words + 4 * p.described;
    uint3 a = triangle_at(p, 2 * id.x), b = triangle_at(p, 2 * id.x + 1);
    to.Store3(12 * id.x, uint3(a.x + (a.y << 16), a.z + (b.x << 16), b.y + (b.z << 16)));
}

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void corners(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    float3 begin = asfloat(uint3(word(at), word(at + 4), word(at + 8)));
    float3 far_a_step = asfloat(uint3(word(at + 16), word(at + 20), word(at + 24)));
    uint order = word(at + 12), v = at + 32 + most * id.x;
    uint low = word(v), high = word(v + 4);
    float3 p = float3(low >> 8, ((high & 0xffff) << 8) + (low & 0xff), high >> 16) * far_a_step + begin;
    uint3 bits = asuint(order == 0 ? p.zyx : order == 1 ? p.yzx : p);
    // (1e10, as bits: a comparison of floats may be taken for one of numbers.)
    to.Store3(12 * id.x, any((bits & 0x7fffffff) > 0x501502f9) ? 0x7fc00000 : bits);
}

cbuffer Keeping : register(b0) {
    // How the geometry lies in its structure's space.
    float4 rows[3];
    // Its triangles, the number of its first one among all, which geometry it is, and of how many.
    uint here, first, geometry, geometries;
    // Its corners: the API's format, bytes from one to the next, where they begin in `from`, how many.
    uint format, stride, corners_at, corners_all;
    // Their numbers: bytes each (0: they count themselves), where they begin in `others`. Where in the pool all this goes.
    // `all_triangles`: bits 0..30 = total triangles, bit 31 = 1 iff `rows` is a non-identity transform.
    uint number_bytes, numbers_at, place, all_triangles;
};

uint bits_at(uint a, uint n) { return (from.Load(a & ~3u) >> (8 * (a & 3))) & ((1u << n) - 1); }
float3 three(uint a, uint n) { return float3(bits_at(a, n), bits_at(a + n / 8, n), bits_at(a + n / 4, n)); }
float3 of_one(float3 v, uint n) { return v / float((1u << n) - 1); }
float3 of_both(float3 v, uint n) {
    float turn = float(1u << (n - 1));
    return max(select(v >= turn, v - 2 * turn, v) / (turn - 1), -1);
}

// As the API reads a corner of its formats: a missing third number is none.
float3 corner_of(uint fmt, uint st, uint c_at, uint c_all, uint n) {
    uint a = c_at + st * min(n, c_all - 1);
    switch (fmt) {
        case 6: return asfloat(from.Load3(a));
        case 10: return f16tof32(uint3(three(a, 16)));
        case 11: return of_one(three(a, 16), 16);
        case 13: return of_both(three(a, 16), 16);
        case 34: return float3(f16tof32(uint2(bits_at(a, 16), bits_at(a + 2, 16))), 0);
        case 35: return of_one(float3(bits_at(a, 16), bits_at(a + 2, 16), 0), 16);
        case 37: return of_both(float3(bits_at(a, 16), bits_at(a + 2, 16), 0), 16);
        case 24: { uint w = from.Load(a); return float3(w & 0x3ff, (w >> 10) & 0x3ff, (w >> 20) & 0x3ff) / 1023.0; }
        case 28: return of_one(three(a, 8), 8);
        case 31: return of_both(three(a, 8), 8);
        case 49: return of_one(float3(bits_at(a, 8), bits_at(a + 1, 8), 0), 8);
        case 51: return of_both(float3(bits_at(a, 8), bits_at(a + 1, 8), 0), 8);
    }
    return 0;
}

uint number_of(uint n_bytes, uint n_at, uint n) {
    if (n_bytes == 0) return n;
    uint a = n_at + n_bytes * n;
    return n_bytes == 4 ? others.Load(a) : (others.Load(a & ~3u) >> (8 * (a & 2))) & 0xffff;
}

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void positions(uint3 id : SV_DispatchThreadID) {
    uint total_tris = all_triangles & 0x7fffffffu;
    if (id.x == 0) {
        to.Store(place + 4 + 4 * geometry, first);
        if (geometry == 0) to.Store(place, geometries);
        if (geometry + 1 == geometries) to.Store(place + 4 + 4 * geometries, total_tris);
    }
    if (id.x >= here) return;
    bool has_xform = (all_triangles & 0x80000000u) != 0u;
    uint dst = place + 4 * (geometries + 2) + 36 * (first + id.x);
    for (uint c = 0; c < 3; ++c) {
        float3 p3 = corner_of(format, stride, corners_at, corners_all, number_of(number_bytes, numbers_at, 3 * id.x + c));
        if (has_xform) {
            float4 p = float4(p3, 1);
            p3 = float3(dot(rows[0], p), dot(rows[1], p), dot(rows[2], p));
        }
        to.Store3(dst + 12 * c, asuint(p3));
    }
}

cbuffer BatchKeeping : register(b0) {
    // Byte offset in `jobs` (t2) where `uint2 grp_map[groups]` begins; 96-byte job descriptors start at 0.
    uint group_map_offset;
};

[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void positions_batch(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint2 gm = jobs.Load2(group_map_offset + 8u * gid.x);
    uint jb = gm.x * 96u;
    uint4 h0 = jobs.Load4(jb + 48u); // here, first, geometry, geometries
    uint4 h1 = jobs.Load4(jb + 64u); // format, stride, corners_at, corners_all
    uint4 h2 = jobs.Load4(jb + 80u); // number_bytes, numbers_at, place, all_triangles_flags
    uint tri_id = gm.y + gtid.x;
    uint total_tris = h2.w & 0x7fffffffu;
    if (tri_id == 0) {
        to.Store(h2.z + 4u + 4u * h0.z, h0.y);
        if (h0.z == 0) to.Store(h2.z, h0.w);
        if (h0.z + 1u == h0.w) to.Store(h2.z + 4u + 4u * h0.w, total_tris);
    }
    if (tri_id >= h0.x) return;
    bool has_xform = (h2.w & 0x80000000u) != 0u;
    float4 r0 = 0, r1 = 0, r2 = 0;
    if (has_xform) {
        r0 = asfloat(jobs.Load4(jb));
        r1 = asfloat(jobs.Load4(jb + 16u));
        r2 = asfloat(jobs.Load4(jb + 32u));
    }
    uint dst = h2.z + 4u * (h0.w + 2u) + 36u * (h0.y + tri_id);
    for (uint c = 0; c < 3; ++c) {
        float3 p3 = corner_of(h1.x, h1.y, h1.z, h1.w, number_of(h2.x, h2.y, 3u * tri_id + c));
        if (has_xform) {
            float4 p = float4(p3, 1);
            p3 = float3(dot(r0, p), dot(r1, p), dot(r2, p));
        }
        to.Store3(dst + 12u * c, asuint(p3));
    }
}

// What the list of places says of memory without a structure, and of one whose triangles are not kept.
static const uint NOBODY = 0xffffffff, UNKEPT = 0xfffffffe;

cbuffer Finding : register(b0) {
    // How many instances, where their descriptions begin in `from`, where in the pool the answers go (all ones: nobody asks).
    uint many, descriptions, answers;
    // Where the structures' memory begins, and how many entries `others` has.
    uint low, high, entries;
};

// 4-lane coalesced instance filter: adjacent threads load/store contiguous 16-byte chunks (64B instance = 4 lanes),
// combining the 3 transform-row finiteness checks via WaveReadLaneAt before lane 3 validates the BLAS address.
[RootSignature(ROOT)]
[numthreads(64, 1, 1)]
void instances(uint3 id : SV_DispatchThreadID) {
    uint inst = id.x >> 2;
    uint part = id.x & 3u;
    if (inst >= many) return;
    uint4 w = from.Load4(descriptions + 16u * id.x);
    bool row_ok = part < 3u ? all((w & 0x7f800000u) != 0x7f800000u) : true;
    uint lane0 = WaveGetLaneIndex() & ~3u;
    bool finite = WaveReadLaneAt(row_ok, lane0)
               && WaveReadLaneAt(row_ok, lane0 + 1u)
               && WaveReadLaneAt(row_ok, lane0 + 2u);
    if (part == 3u) {
        uint2 a = w.zw;
        uint n = (a.x - low) / 256u;
        bool ours = a.y - high == (a.x < low ? 1u : 0u) && n < entries && (a.x & 255u) == 0u;
        uint place = ours ? others.Load(4u * n) : NOBODY;
        w.y &= 0x0fffffffu;
        if (place == NOBODY || !finite) w = uint4(w.x & 0x00ffffffu, w.y, 0u, 0u);
        if (answers != NOBODY) to.Store(answers + 4u * inst, place == UNKEPT ? NOBODY : place);
    }
    beside.Store4(16u * id.x, w);
}

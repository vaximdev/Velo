ByteAddressBuffer tiled : register(t0);
RWByteAddressBuffer linearRows : register(u0);

cbuffer Mip : register(b0) {
    uint width;
    uint height;
    uint pitchBlocks;
    uint elementBytes;
    uint rowPitch;
    uint xShift;
    uint yShift;
    uint xMask;
    uint yMask;
    uint tailX;
    uint tailY;
};

uint spread(uint value, uint mask) {
    uint offset = 0;
    while (mask != 0) {
        uint bit = mask & (0u - mask);
        offset |= bit & (0u - (value & 1u));
        mask ^= bit;
        value >>= 1;
    }
    return offset;
}

uint tileRow(uint y) {
    y += tailY;
    return ((y >> yShift) * pitchBlocks << 12) + spread(y, yMask);
}

uint tileColumn(uint x) {
    x += tailX;
    return ((x >> xShift) << 12) + spread(x, xMask);
}

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint columnBytes = id.x * 16;
    if (id.y >= height || columnBytes >= rowPitch)
        return;

    uint run = 16 / elementBytes;
    uint x = id.x * run;
    uint dest = id.y * rowPitch + columnBytes;
    uint row = tileRow(id.y);
    uint4 words = 0;

    // For thin SW_4KB_S the first 16 bytes along X are contiguous.
    // Only use that property when the mip-tail offset preserves alignment.
    if (x + run <= width && ((x + tailX) & (run - 1)) == 0) {
        words = tiled.Load4(row + tileColumn(x));
    } else {
        // A partial group can contain 1- or 2-byte elements. Pack them
        // into dwords in registers so each output dword has one writer.
        [unroll]
        for (uint i = 0; i < 16; ++i) {
            uint column = x + i / elementBytes;
            if (column < width) {
                uint address = row + tileColumn(column) + i % elementBytes;
                uint value = tiled.Load(address & ~3u);
                uint byteValue = (value >> (8 * (address & 3u))) & 255;
                words[i / 4] |= byteValue << (8 * (i & 3u));
            }
        }
    }
    linearRows.Store4(dest, words);
}

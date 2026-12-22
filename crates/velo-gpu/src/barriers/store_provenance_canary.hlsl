RWTexture2D<uint> image_uav : register(u0);
RWByteAddressBuffer data : register(u1);
Texture2D<uint> image_srv : register(t0);

[numthreads(1, 1, 1)]
void write_buffer() {
    data.Store3(0, uint3(1, 1, 1));
}

[numthreads(1, 1, 1)]
void write_image() {
    image_uav[uint2(0, 0)] = 0xcafe1234;
}

[numthreads(1, 1, 1)]
void read_uav() {
    if (data.Load(0) == 1) {
        GroupMemoryBarrierWithGroupSync();
    }
}

[numthreads(1, 1, 1)]
void read_srv() {
    if (image_srv.Load(int3(0, 0, 0)) == 0xcafe1234) {
        GroupMemoryBarrierWithGroupSync();
    }
}

[numthreads(1, 1, 1)]
void verify() {
    data.Store(0, image_srv.Load(int3(0, 0, 0)));
}

[numthreads(1, 1, 1)]
void local_only() {
    GroupMemoryBarrierWithGroupSync();
}

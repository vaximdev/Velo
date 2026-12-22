use std::ffi::c_void;

pub mod slot {
    pub const CLOSE: usize = 0x48;
    pub const DRAW_INSTANCED: usize = 0x60;
    pub const DRAW_INDEXED_INSTANCED: usize = 0x68;
    pub const DISPATCH: usize = 0x70;
    pub const IA_SET_PRIMITIVE_TOPOLOGY: usize = 0xa0;
    pub const OM_SET_STENCIL_REF: usize = 0xc0;
    pub const SET_PIPELINE_STATE: usize = 0xc8;
    pub const SET_DESCRIPTOR_HEAPS: usize = 0x100;
    pub const SET_COMPUTE_ROOT_SIGNATURE: usize = 0x108;
    pub const SET_COMPUTE_ROOT_DESCRIPTOR_TABLE: usize = 0x118;
    pub const SET_GRAPHICS_ROOT_DESCRIPTOR_TABLE: usize = 0x120;
    pub const SET_COMPUTE_ROOT_CONSTANTS: usize = 0x138;
    pub const SET_GRAPHICS_ROOT_CONSTANTS: usize = 0x140;
    pub const SET_COMPUTE_ROOT_SRV: usize = 0x158;
    pub const SET_GRAPHICS_ROOT_SRV: usize = 0x160;
    pub const SET_COMPUTE_ROOT_UAV: usize = 0x168;
    pub const SET_GRAPHICS_ROOT_UAV: usize = 0x170;
    pub const IA_SET_INDEX_BUFFER: usize = 0x178;
    pub const IA_SET_VERTEX_BUFFERS: usize = 0x180;
    pub const EXECUTE_INDIRECT: usize = 0x1e8;
    pub const COPY_RESOURCE_X: usize = 0x2b0;
    pub const RS_SET_SHADING_RATE_IMAGE: usize = 0x3f8;
    pub const SET_PACKED_STATE: usize = 0x400;
    pub const DISPATCH_MESH: usize = 0x408;
    pub const PIPELINE_SYNC: usize = 0x418;
    pub const RESET_X: usize = 0x458;
    pub const BARRIER_GROUPS: usize = 0x490;
}

pub mod device_slot {
    pub const CREATE_COMMAND_ALLOCATOR: usize = 0x48;
    pub const CREATE_DESCRIPTOR_HEAP: usize = 0x70;
    pub const DESCRIPTOR_INCREMENT: usize = 0x78;
    pub const CREATE_CONSTANT_BUFFER_VIEW: usize = 0x88;
    pub const CREATE_SHADER_RESOURCE_VIEW: usize = 0x90;
    pub const CREATE_UNORDERED_ACCESS_VIEW: usize = 0x98;
    pub const CREATE_RENDER_TARGET_VIEW: usize = 0xa0;
    pub const CREATE_DEPTH_STENCIL_VIEW: usize = 0xa8;
    pub const COPY_DESCRIPTORS_SIMPLE: usize = 0xc0;
    pub const CREATE_COMMITTED_RESOURCE: usize = 0xd8;
    pub const CREATE_FENCE: usize = 0x120;
    pub const CREATE_QUERY_HEAP: usize = 0x138;
    pub const CREATE_SAMPLER: usize = 0x1e8;
    pub const CREATE_PLACED_SHADER_RESOURCE_VIEW: usize = 0x230;
    pub const CREATE_PLACED_UNORDERED_ACCESS_VIEW: usize = 0x238;
    pub const CREATE_PLACED_RESOURCE: usize = 0x428;
}

pub mod heap_slot {
    pub const CPU_START: usize = 0x48;
    pub const GPU_START: usize = 0x50;
}

pub mod allocator_slot {
    pub const REGISTER: usize = 0x48;
}

pub mod object_slot {
    pub const RELEASE: usize = 0x10;
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VertexBufferView {
    pub location: u64,
    pub size: u32,
    pub stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexBufferView {
    pub location: u64,
    pub size: u32,
    pub format: u32,
}

/// `D3D12_BARRIER_GROUP`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BarrierGroup {
    pub kind: u32,
    pub count: u32,
    pub barriers: u64,
}

/// The result a null command list reports for a call that returns one.
pub const E_POINTER: i32 = 0x8000_4003_u32 as i32;

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootStage {
    Graphics = 0,
    Compute = 1,
}

impl RootStage {
    pub const fn from_raw(raw_value: u32) -> Option<Self> {
        match raw_value {
            0 => Some(Self::Graphics),
            1 => Some(Self::Compute),
            _ => None,
        }
    }

    const fn table_slot(self) -> usize {
        match self {
            Self::Graphics => slot::SET_GRAPHICS_ROOT_DESCRIPTOR_TABLE,
            Self::Compute => slot::SET_COMPUTE_ROOT_DESCRIPTOR_TABLE,
        }
    }

    const fn constants_slot(self) -> usize {
        match self {
            Self::Graphics => slot::SET_GRAPHICS_ROOT_CONSTANTS,
            Self::Compute => slot::SET_COMPUTE_ROOT_CONSTANTS,
        }
    }

    const fn view_slot(self, category: RootViewKind) -> usize {
        match (self, category) {
            (Self::Graphics, RootViewKind::Srv) => slot::SET_GRAPHICS_ROOT_SRV,
            (Self::Graphics, RootViewKind::Uav) => slot::SET_GRAPHICS_ROOT_UAV,
            (Self::Compute, RootViewKind::Srv) => slot::SET_COMPUTE_ROOT_SRV,
            (Self::Compute, RootViewKind::Uav) => slot::SET_COMPUTE_ROOT_UAV,
        }
    }
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootViewKind {
    Srv = 0,
    Uav = 1,
}

impl RootViewKind {
    pub const fn from_raw(raw_value: u32) -> Option<Self> {
        match raw_value {
            0 => Some(Self::Srv),
            1 => Some(Self::Uav),
            _ => None,
        }
    }
}

/// Native recording of the draw, dispatch and binding commands a title context issues.
pub trait Recorder {
    /// # Safety
    /// The recorder's command list is live and owned by the calling thread.
    unsafe fn draw_instanced(
        &self,
        vertex_count: u32,
        instance_count: u32,
        start_vertex: u32,
        start_instance: u32,
    );

    /// # Safety
    /// The recorder's command list is live and owned by the calling thread.
    unsafe fn draw_indexed_instanced(
        &self,
        index_count: u32,
        instance_count: u32,
        start_index: u32,
        base_vertex: i32,
        start_instance: u32,
    );

    /// # Safety
    /// The recorder's command list is live and owned by the calling thread.
    unsafe fn dispatch(&self, x: u32, y: u32, z: u32);

    /// # Safety
    /// The recorder's command list is live and owned by the calling thread.
    unsafe fn dispatch_mesh(&self, x: u32, y: u32, z: u32);

    /// # Safety
    /// The command list is live and the signature and buffers are live title objects or null.
    unsafe fn execute_indirect(
        &self,
        signature: u64,
        max_count: u32,
        arguments: u64,
        arguments_offset: u64,
        count_buffer: u64,
        count_offset: u64,
    );

    /// # Safety
    /// The recorder's command list is live and owned by the calling thread.
    unsafe fn ia_set_primitive_topology(&self, topology: u32);

    /// # Safety
    /// The command list is live and `view` is null or points at one readable view.
    unsafe fn ia_set_index_buffer(&self, view: *const IndexBufferView);

    /// # Safety
    /// The command list is live and `views` points at `count` readable views.
    unsafe fn ia_set_vertex_buffers(
        &self,
        start_slot: u32,
        count: u32,
        views: *const VertexBufferView,
    );

    /// # Safety
    /// The recorder's command list is live and owned by the calling thread.
    unsafe fn om_set_stencil_ref(&self, value: u32);

    /// # Safety
    /// The command list is live and `resource` is a live title object or null.
    unsafe fn rs_set_shading_rate_image(&self, resource: u64);

    /// # Safety
    /// The command list is live and `pipeline` is a live title pipeline state.
    unsafe fn set_pipeline_state(&self, pipeline: u64);

    /// # Safety
    /// The command list is live and `signature` is a live title root signature.
    unsafe fn set_compute_root_signature(&self, signature: u64);

    /// # Safety
    /// The recorder's command list is live, open and owned by the calling thread.
    unsafe fn close(&self) -> i32;

    /// # Safety
    /// The command list is closed and `allocator` is a live allocator no open list records into.
    unsafe fn reset_x(&self, allocator: u64, pipeline: u64, flags: u32) -> i32;

    /// # Safety
    /// The command list is live and `dst` and `src` are live title resources.
    unsafe fn copy_resource_x(&self, dst: u64, src: u64, flags: u32);

    /// # Safety
    /// The command list is live and `groups` points at `count` readable barrier groups.
    unsafe fn barrier_groups(&self, count: u32, groups: *const BarrierGroup);

    /// # Safety
    /// The recorder's command list is live and owned by the calling thread.
    unsafe fn set_root_descriptor_table(&self, stage: RootStage, index: u32, base: u64);

    /// # Safety
    /// The command list is live and `values` points at `count` readable words.
    unsafe fn set_root_constants(
        &self,
        stage: RootStage,
        index: u32,
        count: u32,
        values: *const u32,
        dest_offset: u32,
    );

    /// # Safety
    /// The recorder's command list is live and owned by the calling thread.
    unsafe fn set_root_view(&self, stage: RootStage, kind: RootViewKind, index: u32, address: u64);
}

/// Records on a title command list through that list's own method table.
#[derive(Debug, Clone, Copy)]
pub struct ListRecorder {
    list: *mut c_void,
}

impl ListRecorder {
    /// # Safety
    /// `list` is a live command list object whose first word points at its method table.
    pub const unsafe fn new(list: *mut c_void) -> Self {
        Self { list }
    }

    unsafe fn method<F: Copy>(&self, slot: usize) -> F {
        unsafe { method_at(self.list, slot) }
    }
}

unsafe fn method_at<F: Copy>(object: *mut c_void, slot: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<*const ()>()) };
    unsafe {
        let table = object.cast::<*const *const ()>().read();
        table.byte_add(slot).cast::<F>().read()
    }
}

type Words1 = unsafe extern "system" fn(*mut c_void, u32);
type Words3 = unsafe extern "system" fn(*mut c_void, u32, u32, u32);
type Words4 = unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32);
type DrawIndexed = unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32);
type Indirect = unsafe extern "system" fn(*mut c_void, u64, u32, u64, u64, u64, u64);
type Object1 = unsafe extern "system" fn(*mut c_void, u64);
type RootAddress = unsafe extern "system" fn(*mut c_void, u32, u64);
type RootConstants = unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32);
type IndexBuffer = unsafe extern "system" fn(*mut c_void, *const IndexBufferView);
type VertexBuffers = unsafe extern "system" fn(*mut c_void, u32, u32, *const VertexBufferView);
type Close = unsafe extern "system" fn(*mut c_void) -> i32;
type ResetX = unsafe extern "system" fn(*mut c_void, u64, u64, u32) -> i32;
type CopyResourceX = unsafe extern "system" fn(*mut c_void, u64, u64, u32);
type BarrierGroups = unsafe extern "system" fn(*mut c_void, u32, *const BarrierGroup);
type DescriptorHeaps = unsafe extern "system" fn(*mut c_void, u32, *const u64);
type PackedState = unsafe extern "system" fn(*mut c_void, *const u32);
type PipelineSync = unsafe extern "system" fn(*mut c_void, u32, u32, u64, u64);
type RegisterAllocator = unsafe extern "system" fn(*mut c_void, usize, *mut c_void);
type CreateAllocator =
    unsafe extern "system" fn(*mut c_void, u32, *const c_void, *mut *mut c_void) -> i32;
type CreateDescribed =
    unsafe extern "system" fn(*mut c_void, *const c_void, *const c_void, *mut *mut c_void) -> i32;
type DescriptorIncrement = unsafe extern "system" fn(*mut c_void, u32) -> u32;
type CreateFence =
    unsafe extern "system" fn(*mut c_void, u64, u32, *const c_void, *mut *mut c_void) -> i32;
type CreateCommitted = unsafe extern "system" fn(
    *mut c_void,
    *const c_void,
    u32,
    *const c_void,
    u32,
    *const c_void,
    *const c_void,
    *mut *mut c_void,
) -> i32;
type DescribedView = unsafe extern "system" fn(*mut c_void, *const c_void, u64);
type ResourceView = unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64);
type CountedResourceView =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const c_void, u64);
type CopyDescriptors = unsafe extern "system" fn(*mut c_void, u32, u64, u64, u32);
type PlacedView = unsafe extern "system" fn(*mut c_void, *const c_void, *const c_void, u64);
type CreatePlaced = unsafe extern "system" fn(
    *mut c_void,
    u64,
    *const c_void,
    u32,
    *const c_void,
    *const c_void,
    *mut *mut c_void,
) -> i32;
type HeapStart = unsafe extern "system" fn(*mut c_void) -> u64;
type Release = unsafe extern "system" fn(*mut c_void) -> u32;

impl Recorder for ListRecorder {
    unsafe fn draw_instanced(
        &self,
        vertex_count: u32,
        instance_count: u32,
        start_vertex: u32,
        start_instance: u32,
    ) {
        unsafe {
            self.method::<Words4>(slot::DRAW_INSTANCED)(
                self.list,
                vertex_count,
                instance_count,
                start_vertex,
                start_instance,
            );
        }
    }

    unsafe fn draw_indexed_instanced(
        &self,
        index_count: u32,
        instance_count: u32,
        start_index: u32,
        base_vertex: i32,
        start_instance: u32,
    ) {
        unsafe {
            self.method::<DrawIndexed>(slot::DRAW_INDEXED_INSTANCED)(
                self.list,
                index_count,
                instance_count,
                start_index,
                base_vertex,
                start_instance,
            );
        }
    }

    unsafe fn dispatch(&self, x: u32, y: u32, z: u32) {
        unsafe { self.method::<Words3>(slot::DISPATCH)(self.list, x, y, z) }
    }

    unsafe fn dispatch_mesh(&self, x: u32, y: u32, z: u32) {
        unsafe { self.method::<Words3>(slot::DISPATCH_MESH)(self.list, x, y, z) }
    }

    unsafe fn execute_indirect(
        &self,
        signature: u64,
        maximum_count: u32,
        arguments: u64,
        arguments_offset: u64,
        count_buffer: u64,
        count_offset: u64,
    ) {
        unsafe {
            self.method::<Indirect>(slot::EXECUTE_INDIRECT)(
                self.list,
                signature,
                maximum_count,
                arguments,
                arguments_offset,
                count_buffer,
                count_offset,
            );
        }
    }

    unsafe fn ia_set_primitive_topology(&self, topology: u32) {
        unsafe { self.method::<Words1>(slot::IA_SET_PRIMITIVE_TOPOLOGY)(self.list, topology) }
    }

    unsafe fn ia_set_index_buffer(&self, resource_view: *const IndexBufferView) {
        unsafe { self.method::<IndexBuffer>(slot::IA_SET_INDEX_BUFFER)(self.list, resource_view) }
    }

    unsafe fn ia_set_vertex_buffers(
        &self,
        start_slot: u32,
        total: u32,
        views: *const VertexBufferView,
    ) {
        unsafe {
            self.method::<VertexBuffers>(slot::IA_SET_VERTEX_BUFFERS)(
                self.list, start_slot, total, views,
            );
        }
    }

    unsafe fn om_set_stencil_ref(&self, value: u32) {
        unsafe { self.method::<Words1>(slot::OM_SET_STENCIL_REF)(self.list, value) }
    }

    unsafe fn rs_set_shading_rate_image(&self, resource: u64) {
        unsafe { self.method::<Object1>(slot::RS_SET_SHADING_RATE_IMAGE)(self.list, resource) }
    }

    unsafe fn set_pipeline_state(&self, pipeline: u64) {
        unsafe { self.method::<Object1>(slot::SET_PIPELINE_STATE)(self.list, pipeline) }
    }

    unsafe fn set_compute_root_signature(&self, signature: u64) {
        unsafe { self.method::<Object1>(slot::SET_COMPUTE_ROOT_SIGNATURE)(self.list, signature) }
    }

    unsafe fn close(&self) -> i32 {
        unsafe { self.method::<Close>(slot::CLOSE)(self.list) }
    }

    unsafe fn reset_x(&self, allocator: u64, pipeline: u64, flag_bits: u32) -> i32 {
        unsafe { self.method::<ResetX>(slot::RESET_X)(self.list, allocator, pipeline, flag_bits) }
    }

    unsafe fn copy_resource_x(&self, target: u64, source: u64, flag_bits: u32) {
        unsafe {
            self.method::<CopyResourceX>(slot::COPY_RESOURCE_X)(
                self.list, target, source, flag_bits,
            )
        }
    }

    unsafe fn barrier_groups(&self, total: u32, groups: *const BarrierGroup) {
        unsafe { self.method::<BarrierGroups>(slot::BARRIER_GROUPS)(self.list, total, groups) }
    }

    unsafe fn set_root_descriptor_table(&self, stage: RootStage, index: u32, base: u64) {
        unsafe { self.method::<RootAddress>(stage.table_slot())(self.list, index, base) }
    }

    unsafe fn set_root_constants(
        &self,
        stage: RootStage,
        index: u32,
        total: u32,
        values: *const u32,
        dest_offset: u32,
    ) {
        unsafe {
            self.method::<RootConstants>(stage.constants_slot())(
                self.list,
                index,
                total,
                values,
                dest_offset,
            );
        }
    }

    unsafe fn set_root_view(
        &self,
        stage: RootStage,
        category: RootViewKind,
        index: u32,
        address: u64,
    ) {
        unsafe { self.method::<RootAddress>(stage.view_slot(category))(self.list, index, address) }
    }
}

/// # Safety
/// `list` is a live command list object owned by the calling thread.
pub unsafe extern "system" fn draw_instanced(
    list: *mut c_void,
    vertex_count: u32,
    instance_count: u32,
    start_vertex: u32,
    start_instance: u32,
) {
    if list.is_null() {
        return;
    }
    unsafe {
        ListRecorder::new(list).draw_instanced(
            vertex_count,
            instance_count,
            start_vertex,
            start_instance,
        );
    }
}

/// # Safety
/// `list` is a live command list object owned by the calling thread.
pub unsafe extern "system" fn draw_indexed_instanced(
    list: *mut c_void,
    index_count: u32,
    instance_count: u32,
    start_index: u32,
    base_vertex: i32,
    start_instance: u32,
) {
    if list.is_null() {
        return;
    }
    unsafe {
        ListRecorder::new(list).draw_indexed_instanced(
            index_count,
            instance_count,
            start_index,
            base_vertex,
            start_instance,
        );
    }
}

/// # Safety
/// `list` is a live command list object owned by the calling thread.
pub unsafe extern "system" fn dispatch(list: *mut c_void, x: u32, y: u32, z: u32) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).dispatch(x, y, z) }
}

/// # Safety
/// `list` is a live command list object owned by the calling thread.
pub unsafe extern "system" fn dispatch_mesh(list: *mut c_void, x: u32, y: u32, z: u32) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).dispatch_mesh(x, y, z) }
}

/// # Safety
/// `list` is a live command list object and the signature and buffers are live or null.
pub unsafe extern "system" fn execute_indirect(
    list: *mut c_void,
    signature: u64,
    maximum_count: u32,
    arguments: u64,
    arguments_offset: u64,
    count_buffer: u64,
    count_offset: u64,
) {
    if list.is_null() {
        return;
    }
    unsafe {
        ListRecorder::new(list).execute_indirect(
            signature,
            maximum_count,
            arguments,
            arguments_offset,
            count_buffer,
            count_offset,
        );
    }
}

/// # Safety
/// `list` is a live command list object owned by the calling thread.
pub unsafe extern "system" fn ia_set_primitive_topology(list: *mut c_void, topology: u32) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).ia_set_primitive_topology(topology) }
}

/// # Safety
/// `list` is a live command list object and `view` is null or one readable view.
pub unsafe extern "system" fn ia_set_index_buffer(
    list: *mut c_void,
    resource_view: *const IndexBufferView,
) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).ia_set_index_buffer(resource_view) }
}

/// # Safety
/// `list` is a live command list object and `views` points at `count` readable views.
pub unsafe extern "system" fn ia_set_vertex_buffers(
    list: *mut c_void,
    start_slot: u32,
    total: u32,
    views: *const VertexBufferView,
) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).ia_set_vertex_buffers(start_slot, total, views) }
}

/// # Safety
/// `list` is a live command list object owned by the calling thread.
pub unsafe extern "system" fn om_set_stencil_ref(list: *mut c_void, value: u32) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).om_set_stencil_ref(value) }
}

/// # Safety
/// `list` is a live command list object and `resource` is a live title object or null.
pub unsafe extern "system" fn rs_set_shading_rate_image(list: *mut c_void, resource: u64) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).rs_set_shading_rate_image(resource) }
}

/// # Safety
/// `list` is a live command list object and `pipeline` is a live title pipeline state.
pub unsafe extern "system" fn set_pipeline_state(list: *mut c_void, pipeline: u64) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).set_pipeline_state(pipeline) }
}

/// # Safety
/// `list` is a live command list object and `signature` is a live title root signature.
pub unsafe extern "system" fn set_compute_root_signature(list: *mut c_void, signature: u64) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).set_compute_root_signature(signature) }
}

/// # Safety
/// `list` is null or a live, open command list object owned by the calling thread.
pub unsafe extern "system" fn close(list: *mut c_void) -> i32 {
    if list.is_null() {
        return E_POINTER;
    }
    unsafe { ListRecorder::new(list).close() }
}

/// # Safety
/// `list` is null or a closed command list object and `allocator` is a live allocator.
pub unsafe extern "system" fn reset_x(
    list: *mut c_void,
    allocator: u64,
    pipeline: u64,
    flag_bits: u32,
) -> i32 {
    if list.is_null() {
        return E_POINTER;
    }
    unsafe { ListRecorder::new(list).reset_x(allocator, pipeline, flag_bits) }
}

/// # Safety
/// `list` is a live command list object and `dst` and `src` are live title resources.
pub unsafe extern "system" fn copy_resource_x(
    list: *mut c_void,
    target: u64,
    source: u64,
    flag_bits: u32,
) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).copy_resource_x(target, source, flag_bits) }
}

/// # Safety
/// `list` is a live command list object and `groups` points at `count` readable barrier groups.
pub unsafe extern "system" fn barrier_groups(
    list: *mut c_void,
    total: u32,
    groups: *const BarrierGroup,
) {
    if list.is_null() {
        return;
    }
    unsafe { ListRecorder::new(list).barrier_groups(total, groups) }
}

/// # Safety
/// `list` is a live command list object owned by the calling thread.
pub unsafe extern "system" fn set_root_descriptor_table(
    list: *mut c_void,
    stage: u32,
    index: u32,
    base: u64,
) {
    if list.is_null() {
        return;
    }
    let Some(stage) = RootStage::from_raw(stage) else {
        return;
    };
    unsafe { ListRecorder::new(list).set_root_descriptor_table(stage, index, base) }
}

/// # Safety
/// `list` is a live command list object and `values` points at `count` readable words.
pub unsafe extern "system" fn set_root_constants(
    list: *mut c_void,
    stage: u32,
    index: u32,
    total: u32,
    values: *const u32,
    dest_offset: u32,
) {
    if list.is_null() {
        return;
    }
    let Some(stage) = RootStage::from_raw(stage) else {
        return;
    };
    unsafe { ListRecorder::new(list).set_root_constants(stage, index, total, values, dest_offset) }
}

/// # Safety
/// `list` is a live command list object owned by the calling thread.
pub unsafe extern "system" fn set_root_view(
    list: *mut c_void,
    stage: u32,
    category: u32,
    index: u32,
    address: u64,
) {
    if list.is_null() {
        return;
    }
    let (Some(stage), Some(category)) =
        (RootStage::from_raw(stage), RootViewKind::from_raw(category))
    else {
        return;
    };
    unsafe { ListRecorder::new(list).set_root_view(stage, category, index, address) }
}

/// # Safety
/// `list` is null or a live, open command list object and `heaps` points at `count` heap pointers.
pub unsafe extern "system" fn set_descriptor_heaps(
    list: *mut c_void,
    total: u32,
    heaps: *const u64,
) {
    if list.is_null() {
        return;
    }
    unsafe { method_at::<DescriptorHeaps>(list, slot::SET_DESCRIPTOR_HEAPS)(list, total, heaps) }
}

/// # Safety
/// `list` is null or a live, open command list object and `words` points at the two state words.
pub unsafe extern "system" fn set_packed_state(list: *mut c_void, data_words: *const u32) {
    if list.is_null() {
        return;
    }
    unsafe { method_at::<PackedState>(list, slot::SET_PACKED_STATE)(list, data_words) }
}

/// # Safety
/// `list` is null or a live, open command list object owned by the calling thread.
pub unsafe extern "system" fn pipeline_sync(
    list: *mut c_void,
    action: u32,
    scope: u32,
    object: u64,
    bit_mask: u64,
) {
    if list.is_null() {
        return;
    }
    unsafe {
        method_at::<PipelineSync>(list, slot::PIPELINE_SYNC)(list, action, scope, object, bit_mask);
    }
}

/// # Safety
/// `allocator` is null or a live command allocator and `callback` is the title entry it calls
/// with `owner`.
pub unsafe extern "system" fn register_allocator(
    allocator: *mut c_void,
    callback: usize,
    holder: *mut c_void,
) {
    if allocator.is_null() {
        return;
    }
    unsafe {
        method_at::<RegisterAllocator>(allocator, allocator_slot::REGISTER)(
            allocator, callback, holder,
        );
    }
}

/// # Safety
/// `device` is null or the live title device, `iid` names the allocator interface and `out` is
/// writable.
pub unsafe extern "system" fn create_command_allocator(
    device: *mut c_void,
    category: u32,
    interface_id: *const c_void,
    output: *mut *mut c_void,
) -> i32 {
    if device.is_null() {
        return E_POINTER;
    }
    unsafe {
        method_at::<CreateAllocator>(device, device_slot::CREATE_COMMAND_ALLOCATOR)(
            device,
            category,
            interface_id,
            output,
        )
    }
}

/// # Safety
/// `device` is null or the live title device, `desc` is a readable heap description and `out` is
/// writable.
pub unsafe extern "system" fn create_descriptor_heap(
    device: *mut c_void,
    descriptor: *const c_void,
    interface_id: *const c_void,
    output: *mut *mut c_void,
) -> i32 {
    if device.is_null() {
        return E_POINTER;
    }
    unsafe {
        method_at::<CreateDescribed>(device, device_slot::CREATE_DESCRIPTOR_HEAP)(
            device,
            descriptor,
            interface_id,
            output,
        )
    }
}

/// # Safety
/// `device` is null or the live title device.
pub unsafe extern "system" fn descriptor_increment(device: *mut c_void, category: u32) -> u32 {
    if device.is_null() {
        return 0;
    }
    unsafe {
        method_at::<DescriptorIncrement>(device, device_slot::DESCRIPTOR_INCREMENT)(
            device, category,
        )
    }
}

/// # Safety
/// `device` is null or the live title device, `iid` names the fence interface and `out` is
/// writable.
pub unsafe extern "system" fn create_fence(
    device: *mut c_void,
    initial: u64,
    flag_bits: u32,
    interface_id: *const c_void,
    output: *mut *mut c_void,
) -> i32 {
    if device.is_null() {
        return E_POINTER;
    }
    unsafe {
        method_at::<CreateFence>(device, device_slot::CREATE_FENCE)(
            device,
            initial,
            flag_bits,
            interface_id,
            output,
        )
    }
}

/// # Safety
/// `device` is null or the live title device, `desc` is a readable query heap description and
/// `out` is writable.
pub unsafe extern "system" fn create_query_heap(
    device: *mut c_void,
    descriptor: *const c_void,
    interface_id: *const c_void,
    output: *mut *mut c_void,
) -> i32 {
    if device.is_null() {
        return E_POINTER;
    }
    unsafe {
        method_at::<CreateDescribed>(device, device_slot::CREATE_QUERY_HEAP)(
            device,
            descriptor,
            interface_id,
            output,
        )
    }
}

/// # Safety
/// `device` is null or the live title device, `properties` and `desc` are readable, `clear` is
/// null or readable and `out` is writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn create_committed_resource(
    device: *mut c_void,
    properties: *const c_void,
    heap_flags: u32,
    descriptor: *const c_void,
    current_state: u32,
    clear: *const c_void,
    interface_id: *const c_void,
    output: *mut *mut c_void,
) -> i32 {
    if device.is_null() {
        return E_POINTER;
    }
    unsafe {
        method_at::<CreateCommitted>(device, device_slot::CREATE_COMMITTED_RESOURCE)(
            device,
            properties,
            heap_flags,
            descriptor,
            current_state,
            clear,
            interface_id,
            output,
        )
    }
}

/// # Safety
/// `device` is null or the live title device, `desc` is a readable constant-buffer view
/// description and `handle` is a descriptor of its heap.
pub unsafe extern "system" fn create_constant_buffer_view(
    device: *mut c_void,
    descriptor: *const c_void,
    raw_handle: u64,
) {
    if device.is_null() {
        return;
    }
    unsafe {
        method_at::<DescribedView>(device, device_slot::CREATE_CONSTANT_BUFFER_VIEW)(
            device, descriptor, raw_handle,
        );
    }
}

/// # Safety
/// `device` is null or the live title device, `resource` is null or a live resource, `desc` is
/// null or a readable view description and `handle` is a descriptor of its heap.
pub unsafe extern "system" fn create_shader_resource_view(
    device: *mut c_void,
    resource: *mut c_void,
    descriptor: *const c_void,
    raw_handle: u64,
) {
    if device.is_null() {
        return;
    }
    unsafe {
        method_at::<ResourceView>(device, device_slot::CREATE_SHADER_RESOURCE_VIEW)(
            device, resource, descriptor, raw_handle,
        );
    }
}

/// # Safety
/// `device` is null or the live title device, `resource` and `counter` are null or live
/// resources, `desc` is null or a readable view description and `handle` is a descriptor of its
/// heap.
pub unsafe extern "system" fn create_unordered_access_view(
    device: *mut c_void,
    resource: *mut c_void,
    counter: *mut c_void,
    descriptor: *const c_void,
    raw_handle: u64,
) {
    if device.is_null() {
        return;
    }
    unsafe {
        method_at::<CountedResourceView>(device, device_slot::CREATE_UNORDERED_ACCESS_VIEW)(
            device, resource, counter, descriptor, raw_handle,
        );
    }
}

/// # Safety
/// `device` is null or the live title device, `resource` is null or a live resource, `desc` is
/// null or a readable view description and `handle` is a descriptor of its heap.
pub unsafe extern "system" fn create_render_target_view(
    device: *mut c_void,
    resource: *mut c_void,
    descriptor: *const c_void,
    raw_handle: u64,
) {
    if device.is_null() {
        return;
    }
    unsafe {
        method_at::<ResourceView>(device, device_slot::CREATE_RENDER_TARGET_VIEW)(
            device, resource, descriptor, raw_handle,
        );
    }
}

/// # Safety
/// `device` is null or the live title device, `resource` is null or a live resource, `desc` is
/// null or a readable view description and `handle` is a descriptor of its heap.
pub unsafe extern "system" fn create_depth_stencil_view(
    device: *mut c_void,
    resource: *mut c_void,
    descriptor: *const c_void,
    raw_handle: u64,
) {
    if device.is_null() {
        return;
    }
    unsafe {
        method_at::<ResourceView>(device, device_slot::CREATE_DEPTH_STENCIL_VIEW)(
            device, resource, descriptor, raw_handle,
        );
    }
}

/// # Safety
/// `device` is null or the live title device and `to` and `from` each start `count` descriptors
/// of heaps of `kind`.
pub unsafe extern "system" fn copy_descriptors_simple(
    device: *mut c_void,
    total: u32,
    destination: u64,
    origin: u64,
    category: u32,
) {
    if device.is_null() {
        return;
    }
    unsafe {
        method_at::<CopyDescriptors>(device, device_slot::COPY_DESCRIPTORS_SIMPLE)(
            device,
            total,
            destination,
            origin,
            category,
        );
    }
}

/// # Safety
/// `device` is null or the live title device, `desc` is a readable sampler description and
/// `handle` is a descriptor of its heap.
pub unsafe extern "system" fn create_sampler(
    device: *mut c_void,
    descriptor: *const c_void,
    raw_handle: u64,
) {
    if device.is_null() {
        return;
    }
    unsafe {
        method_at::<DescribedView>(device, device_slot::CREATE_SAMPLER)(
            device, descriptor, raw_handle,
        );
    }
}

/// # Safety
/// `device` is null or the live title device, `resource` and `view` are readable descriptions of
/// a placed buffer and its shader view and `handle` is a descriptor of its heap.
pub unsafe extern "system" fn create_placed_shader_resource_view(
    device: *mut c_void,
    resource: *const c_void,
    resource_view: *const c_void,
    raw_handle: u64,
) {
    if device.is_null() {
        return;
    }
    unsafe {
        method_at::<PlacedView>(device, device_slot::CREATE_PLACED_SHADER_RESOURCE_VIEW)(
            device,
            resource,
            resource_view,
            raw_handle,
        );
    }
}

/// # Safety
/// `device` is null or the live title device, `resource` and `view` are readable descriptions of
/// a placed buffer and its unordered view and `handle` is a descriptor of its heap.
pub unsafe extern "system" fn create_placed_unordered_access_view(
    device: *mut c_void,
    resource: *const c_void,
    resource_view: *const c_void,
    raw_handle: u64,
) {
    if device.is_null() {
        return;
    }
    unsafe {
        method_at::<PlacedView>(device, device_slot::CREATE_PLACED_UNORDERED_ACCESS_VIEW)(
            device,
            resource,
            resource_view,
            raw_handle,
        );
    }
}

/// # Safety
/// `device` is null or the live title device, `address` is title memory the resource may be
/// placed at, `desc` is readable, `clear` is null or readable and `out` is writable.
pub unsafe extern "system" fn create_placed_resource(
    device: *mut c_void,
    address: u64,
    descriptor: *const c_void,
    current_state: u32,
    clear: *const c_void,
    interface_id: *const c_void,
    output: *mut *mut c_void,
) -> i32 {
    if device.is_null() {
        return E_POINTER;
    }
    unsafe {
        method_at::<CreatePlaced>(device, device_slot::CREATE_PLACED_RESOURCE)(
            device,
            address,
            descriptor,
            current_state,
            clear,
            interface_id,
            output,
        )
    }
}

/// # Safety
/// `heap` is null or a live descriptor heap.
pub unsafe extern "system" fn heap_cpu_start(heap: *mut c_void) -> u64 {
    if heap.is_null() {
        return 0;
    }
    unsafe { method_at::<HeapStart>(heap, heap_slot::CPU_START)(heap) }
}

/// # Safety
/// `heap` is null or a live shader-visible descriptor heap.
pub unsafe extern "system" fn heap_gpu_start(heap: *mut c_void) -> u64 {
    if heap.is_null() {
        return 0;
    }
    unsafe { method_at::<HeapStart>(heap, heap_slot::GPU_START)(heap) }
}

/// # Safety
/// `object` is null or a live object the caller holds a reference to.
pub unsafe extern "system" fn release(object: *mut c_void) -> u32 {
    if object.is_null() {
        return 0;
    }
    unsafe { method_at::<Release>(object, object_slot::RELEASE)(object) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::ptr;
    use std::slice;

    const SLOTS: usize = 160;
    const STRAY: usize = usize::MAX;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Call {
        slot: usize,
        args: Vec<u64>,
    }

    fn call(slot: usize, arguments: &[u64]) -> Call {
        Call {
            slot,
            args: arguments.to_vec(),
        }
    }

    #[repr(C)]
    struct FakeList {
        functions: *const *const (),
        table: Box<[*const (); SLOTS]>,
        calls: RefCell<Vec<Call>>,
    }

    impl FakeList {
        fn new() -> Box<Self> {
            let mut table = Box::new([stray as *const (); SLOTS]);
            let mut set = |slot: usize, method: *const ()| table[slot / 8] = method;
            set(
                slot::DRAW_INSTANCED,
                words4::<{ slot::DRAW_INSTANCED }> as *const (),
            );
            set(
                slot::DRAW_INDEXED_INSTANCED,
                draw_indexed::<{ slot::DRAW_INDEXED_INSTANCED }> as *const (),
            );
            set(slot::DISPATCH, words3::<{ slot::DISPATCH }> as *const ());
            set(
                slot::DISPATCH_MESH,
                words3::<{ slot::DISPATCH_MESH }> as *const (),
            );
            set(
                slot::EXECUTE_INDIRECT,
                indirect::<{ slot::EXECUTE_INDIRECT }> as *const (),
            );
            set(
                slot::IA_SET_PRIMITIVE_TOPOLOGY,
                words1::<{ slot::IA_SET_PRIMITIVE_TOPOLOGY }> as *const (),
            );
            set(
                slot::OM_SET_STENCIL_REF,
                words1::<{ slot::OM_SET_STENCIL_REF }> as *const (),
            );
            set(
                slot::IA_SET_INDEX_BUFFER,
                index_buffer::<{ slot::IA_SET_INDEX_BUFFER }> as *const (),
            );
            set(
                slot::IA_SET_VERTEX_BUFFERS,
                vertex_buffers::<{ slot::IA_SET_VERTEX_BUFFERS }> as *const (),
            );
            set(
                slot::RS_SET_SHADING_RATE_IMAGE,
                object1::<{ slot::RS_SET_SHADING_RATE_IMAGE }> as *const (),
            );
            set(
                slot::SET_PIPELINE_STATE,
                object1::<{ slot::SET_PIPELINE_STATE }> as *const (),
            );
            set(
                slot::SET_COMPUTE_ROOT_SIGNATURE,
                object1::<{ slot::SET_COMPUTE_ROOT_SIGNATURE }> as *const (),
            );
            set(slot::CLOSE, closes as *const ());
            set(slot::RESET_X, resets as *const ());
            set(slot::COPY_RESOURCE_X, copies as *const ());
            set(slot::BARRIER_GROUPS, barriers as *const ());
            set(slot::SET_DESCRIPTOR_HEAPS, descriptor_heaps as *const ());
            set(slot::SET_PACKED_STATE, packed_state as *const ());
            set(slot::PIPELINE_SYNC, pipeline_syncs as *const ());
            set(
                slot::SET_COMPUTE_ROOT_DESCRIPTOR_TABLE,
                root_address::<{ slot::SET_COMPUTE_ROOT_DESCRIPTOR_TABLE }> as *const (),
            );
            set(
                slot::SET_GRAPHICS_ROOT_DESCRIPTOR_TABLE,
                root_address::<{ slot::SET_GRAPHICS_ROOT_DESCRIPTOR_TABLE }> as *const (),
            );
            set(
                slot::SET_COMPUTE_ROOT_CONSTANTS,
                root_constants::<{ slot::SET_COMPUTE_ROOT_CONSTANTS }> as *const (),
            );
            set(
                slot::SET_GRAPHICS_ROOT_CONSTANTS,
                root_constants::<{ slot::SET_GRAPHICS_ROOT_CONSTANTS }> as *const (),
            );
            set(
                slot::SET_COMPUTE_ROOT_SRV,
                root_address::<{ slot::SET_COMPUTE_ROOT_SRV }> as *const (),
            );
            set(
                slot::SET_GRAPHICS_ROOT_SRV,
                root_address::<{ slot::SET_GRAPHICS_ROOT_SRV }> as *const (),
            );
            set(
                slot::SET_COMPUTE_ROOT_UAV,
                root_address::<{ slot::SET_COMPUTE_ROOT_UAV }> as *const (),
            );
            set(
                slot::SET_GRAPHICS_ROOT_UAV,
                root_address::<{ slot::SET_GRAPHICS_ROOT_UAV }> as *const (),
            );
            let functions = table.as_ptr();
            Box::new(Self {
                functions,
                table,
                calls: RefCell::new(Vec::new()),
            })
        }

        fn of(methods: &[(usize, *const ())]) -> Box<Self> {
            let mut table = Box::new([stray as *const (); SLOTS]);
            for &(slot, method) in methods {
                table[slot / 8] = method;
            }
            let functions = table.as_ptr();
            Box::new(Self {
                functions,
                table,
                calls: RefCell::new(Vec::new()),
            })
        }

        fn device() -> Box<Self> {
            Self::of(&[
                (
                    device_slot::CREATE_COMMAND_ALLOCATOR,
                    creates_allocator as *const (),
                ),
                (
                    device_slot::CREATE_DESCRIPTOR_HEAP,
                    creates_described::<{ device_slot::CREATE_DESCRIPTOR_HEAP }> as *const (),
                ),
                (device_slot::DESCRIPTOR_INCREMENT, increments as *const ()),
                (
                    device_slot::CREATE_COMMITTED_RESOURCE,
                    creates_committed as *const (),
                ),
                (device_slot::CREATE_FENCE, creates_fence as *const ()),
                (
                    device_slot::CREATE_QUERY_HEAP,
                    creates_described::<{ device_slot::CREATE_QUERY_HEAP }> as *const (),
                ),
                (
                    device_slot::CREATE_CONSTANT_BUFFER_VIEW,
                    described_view::<{ device_slot::CREATE_CONSTANT_BUFFER_VIEW }> as *const (),
                ),
                (
                    device_slot::CREATE_SHADER_RESOURCE_VIEW,
                    resource_view::<{ device_slot::CREATE_SHADER_RESOURCE_VIEW }> as *const (),
                ),
                (
                    device_slot::CREATE_UNORDERED_ACCESS_VIEW,
                    counted_resource_view as *const (),
                ),
                (
                    device_slot::CREATE_RENDER_TARGET_VIEW,
                    resource_view::<{ device_slot::CREATE_RENDER_TARGET_VIEW }> as *const (),
                ),
                (
                    device_slot::CREATE_DEPTH_STENCIL_VIEW,
                    resource_view::<{ device_slot::CREATE_DEPTH_STENCIL_VIEW }> as *const (),
                ),
                (
                    device_slot::COPY_DESCRIPTORS_SIMPLE,
                    copies_descriptors as *const (),
                ),
                (
                    device_slot::CREATE_SAMPLER,
                    described_view::<{ device_slot::CREATE_SAMPLER }> as *const (),
                ),
                (
                    device_slot::CREATE_PLACED_SHADER_RESOURCE_VIEW,
                    placed_view::<{ device_slot::CREATE_PLACED_SHADER_RESOURCE_VIEW }> as *const (),
                ),
                (
                    device_slot::CREATE_PLACED_UNORDERED_ACCESS_VIEW,
                    placed_view::<{ device_slot::CREATE_PLACED_UNORDERED_ACCESS_VIEW }>
                        as *const (),
                ),
                (
                    device_slot::CREATE_PLACED_RESOURCE,
                    creates_placed as *const (),
                ),
            ])
        }

        fn heap() -> Box<Self> {
            Self::of(&[
                (object_slot::RELEASE, releases as *const ()),
                (
                    heap_slot::CPU_START,
                    heap_start::<{ heap_slot::CPU_START }> as *const (),
                ),
                (
                    heap_slot::GPU_START,
                    heap_start::<{ heap_slot::GPU_START }> as *const (),
                ),
            ])
        }

        fn allocator() -> Box<Self> {
            Self::of(&[(allocator_slot::REGISTER, registers as *const ())])
        }

        fn this(&self) -> *mut c_void {
            ptr::from_ref(self).cast_mut().cast()
        }

        fn take(&self) -> Vec<Call> {
            self.calls.take()
        }
    }

    fn log(current: *mut c_void, slot: usize, arguments: Vec<u64>) {
        let list = unsafe { &*current.cast::<FakeList>() };
        assert_eq!(list.functions, list.table.as_ptr());
        list.calls.borrow_mut().push(Call {
            slot,
            args: arguments,
        });
    }

    extern "system" fn stray(current: *mut c_void) {
        log(current, STRAY, Vec::new());
    }

    extern "system" fn words1<const SLOT: usize>(current: *mut c_void, number: u32) {
        log(current, SLOT, vec![number.into()]);
    }

    extern "system" fn words3<const SLOT: usize>(
        current: *mut c_void,
        number: u32,
        this_number: u32,
        inner_number: u32,
    ) {
        log(
            current,
            SLOT,
            vec![number.into(), this_number.into(), inner_number.into()],
        );
    }

    extern "system" fn words4<const SLOT: usize>(
        current: *mut c_void,
        number: u32,
        this_number: u32,
        inner_number: u32,
        d: u32,
    ) {
        log(
            current,
            SLOT,
            vec![
                number.into(),
                this_number.into(),
                inner_number.into(),
                d.into(),
            ],
        );
    }

    extern "system" fn draw_indexed<const SLOT: usize>(
        current: *mut c_void,
        number: u32,
        this_number: u32,
        inner_number: u32,
        base_vertex: i32,
        e: u32,
    ) {
        log(
            current,
            SLOT,
            vec![
                number.into(),
                this_number.into(),
                inner_number.into(),
                base_vertex as i64 as u64,
                e.into(),
            ],
        );
    }

    extern "system" fn indirect<const SLOT: usize>(
        current: *mut c_void,
        signature: u64,
        maximum_count: u32,
        arguments: u64,
        arguments_offset: u64,
        count_buffer: u64,
        count_offset: u64,
    ) {
        log(
            current,
            SLOT,
            vec![
                signature,
                maximum_count.into(),
                arguments,
                arguments_offset,
                count_buffer,
                count_offset,
            ],
        );
    }

    extern "system" fn object1<const SLOT: usize>(current: *mut c_void, object: u64) {
        log(current, SLOT, vec![object]);
    }

    const CLOSE_RESULT: i32 = 0x0abc;
    const RESET_RESULT: i32 = 0x8007_000e_u32 as i32;

    extern "system" fn closes(current: *mut c_void) -> i32 {
        log(current, slot::CLOSE, Vec::new());
        CLOSE_RESULT
    }

    extern "system" fn resets(
        current: *mut c_void,
        allocator: u64,
        pipeline: u64,
        flag_bits: u32,
    ) -> i32 {
        log(
            current,
            slot::RESET_X,
            vec![allocator, pipeline, flag_bits.into()],
        );
        RESET_RESULT
    }

    extern "system" fn copies(current: *mut c_void, target: u64, source: u64, flag_bits: u32) {
        log(
            current,
            slot::COPY_RESOURCE_X,
            vec![target, source, flag_bits.into()],
        );
    }

    extern "system" fn barriers(current: *mut c_void, total: u32, groups: *const BarrierGroup) {
        let groups = unsafe { slice::from_raw_parts(groups, total as usize) };
        let mut arguments = vec![total.into()];
        for group in groups {
            arguments.extend([group.kind.into(), group.count.into(), group.barriers]);
        }
        log(current, slot::BARRIER_GROUPS, arguments);
    }

    extern "system" fn descriptor_heaps(current: *mut c_void, total: u32, heaps: *const u64) {
        let heaps = unsafe { slice::from_raw_parts(heaps, total as usize) };
        let mut arguments = vec![total.into()];
        arguments.extend(heaps);
        log(current, slot::SET_DESCRIPTOR_HEAPS, arguments);
    }

    extern "system" fn packed_state(current: *mut c_void, data_words: *const u32) {
        let data_words = unsafe { slice::from_raw_parts(data_words, 2) };
        log(
            current,
            slot::SET_PACKED_STATE,
            data_words
                .iter()
                .map(|&data_word| u64::from(data_word))
                .collect(),
        );
    }

    extern "system" fn pipeline_syncs(
        current: *mut c_void,
        action: u32,
        scope: u32,
        object: u64,
        bit_mask: u64,
    ) {
        log(
            current,
            slot::PIPELINE_SYNC,
            vec![action.into(), scope.into(), object, bit_mask],
        );
    }

    extern "system" fn described_view<const SLOT: usize>(
        current: *mut c_void,
        descriptor: *const c_void,
        raw_handle: u64,
    ) {
        log(current, SLOT, vec![descriptor as u64, raw_handle]);
    }

    extern "system" fn resource_view<const SLOT: usize>(
        current: *mut c_void,
        resource: *mut c_void,
        descriptor: *const c_void,
        raw_handle: u64,
    ) {
        log(
            current,
            SLOT,
            vec![resource as u64, descriptor as u64, raw_handle],
        );
    }

    extern "system" fn placed_view<const SLOT: usize>(
        current: *mut c_void,
        resource: *const c_void,
        resource_view: *const c_void,
        raw_handle: u64,
    ) {
        log(
            current,
            SLOT,
            vec![resource as u64, resource_view as u64, raw_handle],
        );
    }

    extern "system" fn counted_resource_view(
        current: *mut c_void,
        resource: *mut c_void,
        counter: *mut c_void,
        descriptor: *const c_void,
        raw_handle: u64,
    ) {
        let arguments = vec![
            resource as u64,
            counter as u64,
            descriptor as u64,
            raw_handle,
        ];
        log(
            current,
            device_slot::CREATE_UNORDERED_ACCESS_VIEW,
            arguments,
        );
    }

    extern "system" fn copies_descriptors(
        current: *mut c_void,
        total: u32,
        destination: u64,
        origin: u64,
        category: u32,
    ) {
        log(
            current,
            device_slot::COPY_DESCRIPTORS_SIMPLE,
            vec![total.into(), destination, origin, category.into()],
        );
    }

    const MADE: usize = 0xa110_0000;
    const ALLOCATOR_RESULT: i32 = 0x0a11;
    const FENCE_RESULT: i32 = 0x8007_0057_u32 as i32;
    const COMMITTED_RESULT: i32 = 0x0c0d;
    const PLACED_RESULT: i32 = 0x91ac;
    const INCREMENT: u32 = 0x20;
    const HEAP_START: u64 = 0x10_0000;
    const REFERENCES_LEFT: u32 = 7;

    fn made(slot: usize) -> *mut c_void {
        (MADE + slot) as *mut c_void
    }

    extern "system" fn registers(current: *mut c_void, callback: usize, holder: *mut c_void) {
        log(
            current,
            allocator_slot::REGISTER,
            vec![callback as u64, holder as u64],
        );
    }

    extern "system" fn creates_allocator(
        current: *mut c_void,
        category: u32,
        interface_id: *const c_void,
        output: *mut *mut c_void,
    ) -> i32 {
        unsafe { output.write(made(device_slot::CREATE_COMMAND_ALLOCATOR)) };
        log(
            current,
            device_slot::CREATE_COMMAND_ALLOCATOR,
            vec![category.into(), interface_id as u64],
        );
        ALLOCATOR_RESULT
    }

    extern "system" fn creates_described<const SLOT: usize>(
        current: *mut c_void,
        descriptor: *const c_void,
        interface_id: *const c_void,
        output: *mut *mut c_void,
    ) -> i32 {
        unsafe { output.write(made(SLOT)) };
        log(current, SLOT, vec![descriptor as u64, interface_id as u64]);
        SLOT as i32
    }

    extern "system" fn increments(current: *mut c_void, category: u32) -> u32 {
        log(
            current,
            device_slot::DESCRIPTOR_INCREMENT,
            vec![category.into()],
        );
        INCREMENT + category
    }

    extern "system" fn creates_fence(
        current: *mut c_void,
        initial: u64,
        flag_bits: u32,
        interface_id: *const c_void,
        output: *mut *mut c_void,
    ) -> i32 {
        unsafe { output.write(made(device_slot::CREATE_FENCE)) };
        log(
            current,
            device_slot::CREATE_FENCE,
            vec![initial, flag_bits.into(), interface_id as u64],
        );
        FENCE_RESULT
    }

    #[allow(clippy::too_many_arguments)]
    extern "system" fn creates_committed(
        current: *mut c_void,
        properties: *const c_void,
        heap_flags: u32,
        descriptor: *const c_void,
        current_state: u32,
        clear: *const c_void,
        interface_id: *const c_void,
        output: *mut *mut c_void,
    ) -> i32 {
        unsafe { output.write(made(device_slot::CREATE_COMMITTED_RESOURCE)) };
        log(
            current,
            device_slot::CREATE_COMMITTED_RESOURCE,
            vec![
                properties as u64,
                heap_flags.into(),
                descriptor as u64,
                current_state.into(),
                clear as u64,
                interface_id as u64,
            ],
        );
        COMMITTED_RESULT
    }

    extern "system" fn creates_placed(
        current: *mut c_void,
        address: u64,
        descriptor: *const c_void,
        current_state: u32,
        clear: *const c_void,
        interface_id: *const c_void,
        output: *mut *mut c_void,
    ) -> i32 {
        unsafe { output.write(made(device_slot::CREATE_PLACED_RESOURCE)) };
        log(
            current,
            device_slot::CREATE_PLACED_RESOURCE,
            vec![
                address,
                descriptor as u64,
                current_state.into(),
                clear as u64,
                interface_id as u64,
            ],
        );
        PLACED_RESULT
    }

    extern "system" fn heap_start<const SLOT: usize>(current: *mut c_void) -> u64 {
        log(current, SLOT, Vec::new());
        HEAP_START + SLOT as u64
    }

    extern "system" fn releases(current: *mut c_void) -> u32 {
        log(current, object_slot::RELEASE, Vec::new());
        REFERENCES_LEFT
    }

    extern "system" fn root_address<const SLOT: usize>(
        current: *mut c_void,
        index: u32,
        address: u64,
    ) {
        log(current, SLOT, vec![index.into(), address]);
    }

    extern "system" fn root_constants<const SLOT: usize>(
        current: *mut c_void,
        index: u32,
        total: u32,
        values: *const u32,
        dest_offset: u32,
    ) {
        let values = unsafe { slice::from_raw_parts(values, total as usize) };
        let mut arguments = vec![index.into(), total.into(), dest_offset.into()];
        arguments.extend(values.iter().map(|&value| u64::from(value)));
        log(current, SLOT, arguments);
    }

    extern "system" fn index_buffer<const SLOT: usize>(
        current: *mut c_void,
        resource_view: *const IndexBufferView,
    ) {
        let arguments = match unsafe { resource_view.as_ref() } {
            Some(resource_view) => vec![
                1,
                resource_view.location,
                resource_view.size.into(),
                resource_view.format.into(),
            ],
            None => vec![0],
        };
        log(current, SLOT, arguments);
    }

    extern "system" fn vertex_buffers<const SLOT: usize>(
        current: *mut c_void,
        start_slot: u32,
        total: u32,
        views: *const VertexBufferView,
    ) {
        let views = unsafe { slice::from_raw_parts(views, total as usize) };
        let mut arguments = vec![start_slot.into(), total.into()];
        for resource_view in views {
            arguments.extend([
                resource_view.location,
                resource_view.size.into(),
                resource_view.stride.into(),
            ]);
        }
        log(current, SLOT, arguments);
    }

    const GRAPHICS: u32 = RootStage::Graphics as u32;
    const COMPUTE: u32 = RootStage::Compute as u32;
    const SRV: u32 = RootViewKind::Srv as u32;
    const UAV: u32 = RootViewKind::Uav as u32;

    #[test]
    fn views_have_the_d3d12_layout() {
        assert_eq!(size_of::<VertexBufferView>(), 16);
        assert_eq!(std::mem::offset_of!(VertexBufferView, location), 0);
        assert_eq!(std::mem::offset_of!(VertexBufferView, size), 8);
        assert_eq!(std::mem::offset_of!(VertexBufferView, stride), 12);
        assert_eq!(size_of::<IndexBufferView>(), 16);
        assert_eq!(std::mem::offset_of!(IndexBufferView, location), 0);
        assert_eq!(std::mem::offset_of!(IndexBufferView, size), 8);
        assert_eq!(std::mem::offset_of!(IndexBufferView, format), 12);
        assert_eq!(size_of::<BarrierGroup>(), 16);
        assert_eq!(std::mem::offset_of!(BarrierGroup, kind), 0);
        assert_eq!(std::mem::offset_of!(BarrierGroup, count), 4);
        assert_eq!(std::mem::offset_of!(BarrierGroup, barriers), 8);
    }

    #[test]
    fn every_entry_point_calls_its_own_list_method_with_its_arguments() {
        let fake_list = FakeList::new();
        let current = fake_list.this();
        let index_view = IndexBufferView {
            location: 0x1_2000_0040,
            size: 0x600,
            format: 0x39,
        };
        let vertex_views = [
            VertexBufferView {
                location: 0x2_0000_1000,
                size: 0x4000,
                stride: 0x18,
            },
            VertexBufferView {
                location: 0x2_0000_9000,
                size: 0x800,
                stride: 0x0c,
            },
        ];
        let constants = [0x1111_1111_u32, 0x2222_2222, 0x3333_3333];
        unsafe {
            draw_instanced(current, 36, 2, 7, 9);
            draw_indexed_instanced(current, 96, 3, 12, -5, 4);
            dispatch(current, 8, 16, 32);
            dispatch_mesh(current, 77, 1, 1);
            execute_indirect(
                current,
                0xa000,
                1,
                0xb000,
                0x1_0000_0040,
                0xc000,
                0x2_0000_0008,
            );
            ia_set_primitive_topology(current, 4);
            ia_set_index_buffer(current, &index_view);
            ia_set_index_buffer(current, ptr::null());
            ia_set_vertex_buffers(current, 0, 2, vertex_views.as_ptr());
            om_set_stencil_ref(current, 0x80);
            rs_set_shading_rate_image(current, 0x7_0000_0100);
            set_pipeline_state(current, 0x7_0000_0200);
            set_compute_root_signature(current, 0x7_0000_0300);
            set_root_descriptor_table(current, GRAPHICS, 3, 0x9_0000_0200);
            set_root_descriptor_table(current, COMPUTE, 5, 0x9_0000_0400);
            set_root_constants(current, GRAPHICS, 1, 3, constants.as_ptr(), 2);
            set_root_constants(current, COMPUTE, 6, 2, constants.as_ptr(), 0);
            set_root_view(current, GRAPHICS, SRV, 10, 0x3_0000_0000);
            set_root_view(current, GRAPHICS, UAV, 11, 0x3_0000_1000);
            set_root_view(current, COMPUTE, SRV, 12, 0x3_0000_2000);
            set_root_view(current, COMPUTE, UAV, 13, 0x3_0000_3000);
        }
        assert_eq!(
            fake_list.take(),
            vec![
                call(0x60, &[36, 2, 7, 9]),
                call(0x68, &[96, 3, 12, -5_i64 as u64, 4]),
                call(0x70, &[8, 16, 32]),
                call(0x408, &[77, 1, 1]),
                call(
                    0x1e8,
                    &[0xa000, 1, 0xb000, 0x1_0000_0040, 0xc000, 0x2_0000_0008]
                ),
                call(0xa0, &[4]),
                call(0x178, &[1, 0x1_2000_0040, 0x600, 0x39]),
                call(0x178, &[0]),
                call(
                    0x180,
                    &[
                        0,
                        2,
                        0x2_0000_1000,
                        0x4000,
                        0x18,
                        0x2_0000_9000,
                        0x800,
                        0x0c
                    ]
                ),
                call(0xc0, &[0x80]),
                call(0x3f8, &[0x7_0000_0100]),
                call(0xc8, &[0x7_0000_0200]),
                call(0x108, &[0x7_0000_0300]),
                call(0x120, &[3, 0x9_0000_0200]),
                call(0x118, &[5, 0x9_0000_0400]),
                call(0x140, &[1, 3, 2, 0x1111_1111, 0x2222_2222, 0x3333_3333]),
                call(0x138, &[6, 2, 0, 0x1111_1111, 0x2222_2222]),
                call(0x160, &[10, 0x3_0000_0000]),
                call(0x170, &[11, 0x3_0000_1000]),
                call(0x158, &[12, 0x3_0000_2000]),
                call(0x168, &[13, 0x3_0000_3000]),
            ]
        );
    }

    #[test]
    fn the_lifecycle_entry_points_call_their_own_list_methods_and_pass_results_back() {
        let fake_list = FakeList::new();
        let current = fake_list.this();
        let groups = [
            BarrierGroup {
                kind: 1,
                count: 3,
                barriers: 0xb000,
            },
            BarrierGroup {
                kind: 0,
                count: 1,
                barriers: 0xb100,
            },
        ];
        unsafe {
            barrier_groups(current, 2, groups.as_ptr());
            barrier_groups(current, 0, groups.as_ptr());
            copy_resource_x(current, 0xc0_1000, 0xc0_2000, 0x10);
            assert_eq!(close(current), CLOSE_RESULT);
            assert_eq!(
                reset_x(current, 0xa110_c000, 0x7_0000_0200, 6),
                RESET_RESULT
            );
        }
        assert_eq!(
            fake_list.take(),
            vec![
                call(0x490, &[2, 1, 3, 0xb000, 0, 1, 0xb100]),
                call(0x490, &[0]),
                call(0x2b0, &[0xc0_1000, 0xc0_2000, 0x10]),
                call(0x48, &[]),
                call(0x458, &[0xa110_c000, 0x7_0000_0200, 6]),
            ]
        );
    }

    #[test]
    fn an_unknown_stage_or_kind_records_nothing_and_a_known_one_records() {
        let fake_list = FakeList::new();
        let current = fake_list.this();
        let constants = [1_u32];
        unsafe {
            set_root_descriptor_table(current, 2, 0, 0x10);
            set_root_constants(current, 2, 0, 1, constants.as_ptr(), 0);
            set_root_view(current, 2, SRV, 0, 0x10);
            set_root_view(current, GRAPHICS, 2, 0, 0x10);
        }
        assert_eq!(fake_list.take(), Vec::<Call>::new());
        unsafe { set_root_view(current, GRAPHICS, SRV, 0, 0x10) };
        assert_eq!(fake_list.take(), vec![call(0x160, &[0, 0x10])]);
    }

    #[test]
    fn a_null_list_records_nothing_and_a_live_one_records() {
        let null = ptr::null_mut();
        let index_view = IndexBufferView {
            location: 0x1_2000_0040,
            size: 0x600,
            format: 0x39,
        };
        let vertex_view = VertexBufferView {
            location: 0x2_0000_1000,
            size: 0x4000,
            stride: 0x18,
        };
        let constants = [1_u32];
        unsafe {
            draw_instanced(null, 36, 2, 7, 9);
            draw_indexed_instanced(null, 96, 3, 12, -5, 4);
            dispatch(null, 8, 16, 32);
            dispatch_mesh(null, 77, 1, 1);
            execute_indirect(null, 0xa000, 1, 0xb000, 0x40, 0xc000, 0x8);
            ia_set_primitive_topology(null, 4);
            ia_set_index_buffer(null, &index_view);
            ia_set_vertex_buffers(null, 0, 1, &vertex_view);
            om_set_stencil_ref(null, 0x80);
            rs_set_shading_rate_image(null, 0x7_0000_0100);
            set_pipeline_state(null, 0x7_0000_0200);
            set_compute_root_signature(null, 0x7_0000_0300);
            copy_resource_x(null, 0xc0_1000, 0xc0_2000, 0x10);
            barrier_groups(null, 1, &BarrierGroup::default());
            assert_eq!(close(null), E_POINTER);
            assert_eq!(reset_x(null, 0xa110_c000, 0, 0), E_POINTER);
            set_root_descriptor_table(null, GRAPHICS, 3, 0x10);
            set_root_constants(null, COMPUTE, 6, 1, constants.as_ptr(), 0);
            set_root_view(null, GRAPHICS, SRV, 10, 0x10);
        }
        let fake_list = FakeList::new();
        unsafe { ia_set_primitive_topology(fake_list.this(), 5) };
        assert_eq!(fake_list.take(), vec![call(0xa0, &[5])]);
    }

    #[test]
    fn the_step_4_list_entry_points_call_their_own_list_methods_with_their_arguments() {
        let fake_list = FakeList::new();
        let current = fake_list.this();
        let heaps = [0x4ea9_0001_u64, 0x4ea9_0002];
        let data_words = [1_u32, 0x0403_0201];
        unsafe {
            set_descriptor_heaps(current, 2, heaps.as_ptr());
            set_packed_state(current, data_words.as_ptr());
            pipeline_sync(current, 0xc280, 0x2_0000, 0x7_0000_0400, 0xffff_ffff_ff00);
        }
        assert_eq!(
            fake_list.take(),
            vec![
                call(0x100, &[2, 0x4ea9_0001, 0x4ea9_0002]),
                call(0x400, &[1, 0x0403_0201]),
                call(0x418, &[0xc280, 0x2_0000, 0x7_0000_0400, 0xffff_ffff_ff00]),
            ]
        );
    }

    #[test]
    fn the_device_entry_points_call_their_own_device_methods_and_pass_results_back() {
        let device = FakeList::device();
        let current = device.this();
        let location = |address: usize| address as *const c_void;
        let mut outs = [ptr::null_mut::<c_void>(); 6];
        let [allocator, heap, fence, query_heap, resource, positioned] = &mut outs;
        unsafe {
            assert_eq!(
                create_command_allocator(current, 3, location(0x1d0), allocator),
                ALLOCATOR_RESULT
            );
            assert_eq!(
                create_descriptor_heap(current, location(0xde5c), location(0x1d1), heap),
                0x70
            );
            assert_eq!(descriptor_increment(current, 2), INCREMENT + 2);
            assert_eq!(
                create_fence(current, 9, 1, location(0x1d2), fence),
                FENCE_RESULT
            );
            assert_eq!(
                create_query_heap(current, location(0xde5d), location(0x1d3), query_heap),
                0x138
            );
            assert_eq!(
                create_committed_resource(
                    current,
                    location(0x9e09),
                    4,
                    location(0xde5e),
                    0x400,
                    location(0xc1ea),
                    location(0x1d4),
                    resource,
                ),
                COMMITTED_RESULT
            );
            assert_eq!(
                create_placed_resource(
                    current,
                    0x7_0000_1000,
                    location(0xde5f),
                    0xffff_ffff,
                    location(0xc1eb),
                    location(0x1d5),
                    positioned,
                ),
                PLACED_RESULT
            );
        }
        assert_eq!(
            device.take(),
            vec![
                call(0x48, &[3, 0x1d0]),
                call(0x70, &[0xde5c, 0x1d1]),
                call(0x78, &[2]),
                call(0x120, &[9, 1, 0x1d2]),
                call(0x138, &[0xde5d, 0x1d3]),
                call(0xd8, &[0x9e09, 4, 0xde5e, 0x400, 0xc1ea, 0x1d4]),
                call(0x428, &[0x7_0000_1000, 0xde5f, 0xffff_ffff, 0xc1eb, 0x1d5]),
            ]
        );
        assert_eq!(
            outs,
            [
                made(0x48),
                made(0x70),
                made(0x120),
                made(0x138),
                made(0xd8),
                made(0x428)
            ]
        );
    }

    #[test]
    fn the_device_view_entry_points_call_their_own_device_methods_with_every_argument() {
        let device = FakeList::device();
        let current = device.this();
        let location = |address: usize| address as *const c_void;
        let object = |address: usize| address as *mut c_void;
        unsafe {
            create_constant_buffer_view(current, location(0xde50), 0x4a01);
            create_shader_resource_view(current, object(0x4e51), location(0xde51), 0x4a02);
            create_unordered_access_view(
                current,
                object(0x4e52),
                object(0xc042),
                location(0xde52),
                0x4a03,
            );
            create_render_target_view(current, object(0x4e53), location(0xde53), 0x4a04);
            create_depth_stencil_view(current, object(0x4e54), location(0xde54), 0x4a05);
            copy_descriptors_simple(current, 1, 0x4a06, 0x4a07, 2);
            create_sampler(current, location(0xde55), 0x4a08);
            create_placed_shader_resource_view(current, location(0x4e56), location(0xde56), 0x4a09);
            create_placed_unordered_access_view(
                current,
                location(0x4e57),
                location(0xde57),
                0x4a0a,
            );
        }
        assert_eq!(
            device.take(),
            vec![
                call(0x88, &[0xde50, 0x4a01]),
                call(0x90, &[0x4e51, 0xde51, 0x4a02]),
                call(0x98, &[0x4e52, 0xc042, 0xde52, 0x4a03]),
                call(0xa0, &[0x4e53, 0xde53, 0x4a04]),
                call(0xa8, &[0x4e54, 0xde54, 0x4a05]),
                call(0xc0, &[1, 0x4a06, 0x4a07, 2]),
                call(0x1e8, &[0xde55, 0x4a08]),
                call(0x230, &[0x4e56, 0xde56, 0x4a09]),
                call(0x238, &[0x4e57, 0xde57, 0x4a0a]),
            ]
        );
    }

    #[test]
    fn the_heap_and_allocator_entry_points_call_their_own_methods_and_pass_results_back() {
        let heap = FakeList::heap();
        let allocator = FakeList::allocator();
        unsafe {
            assert_eq!(heap_cpu_start(heap.this()), HEAP_START + 0x48);
            assert_eq!(heap_gpu_start(heap.this()), HEAP_START + 0x50);
            assert_eq!(release(heap.this()), REFERENCES_LEFT);
            register_allocator(
                allocator.this(),
                0x1_4555_df10,
                0xc0de_0000_usize as *mut c_void,
            );
        }
        assert_eq!(
            heap.take(),
            vec![call(0x48, &[]), call(0x50, &[]), call(0x10, &[])]
        );
        assert_eq!(
            allocator.take(),
            vec![call(0x48, &[0x1_4555_df10, 0xc0de_0000])]
        );
    }

    #[test]
    fn a_null_object_calls_nothing_and_writes_no_result_and_a_live_one_does() {
        let null = ptr::null_mut();
        let data_words = [1_u32, 2];
        let heaps = [0x4ea9_0001_u64];
        let untouched = 0x5e17_1e1_usize as *mut c_void;
        let mut outs = [untouched; 6];
        let [allocator, heap, fence, query_heap, resource, positioned] = &mut outs;
        let nowhere = ptr::null();
        unsafe {
            set_descriptor_heaps(null, 1, heaps.as_ptr());
            set_packed_state(null, data_words.as_ptr());
            pipeline_sync(null, 0xc280, 0x2_0000, 0, 0xffff_ffff_ff00);
            register_allocator(null, 0x1_4555_df10, null);
            assert_eq!(
                create_command_allocator(null, 3, nowhere, allocator),
                E_POINTER
            );
            assert_eq!(
                create_descriptor_heap(null, nowhere, nowhere, heap),
                E_POINTER
            );
            assert_eq!(descriptor_increment(null, 0), 0);
            assert_eq!(create_fence(null, 0, 1, nowhere, fence), E_POINTER);
            assert_eq!(
                create_query_heap(null, nowhere, nowhere, query_heap),
                E_POINTER
            );
            assert_eq!(
                create_committed_resource(
                    null, nowhere, 0, nowhere, 0x400, nowhere, nowhere, resource
                ),
                E_POINTER
            );
            assert_eq!(
                create_placed_resource(null, 0x1000, nowhere, 0, nowhere, nowhere, positioned),
                E_POINTER
            );
            assert_eq!(heap_cpu_start(null), 0);
            assert_eq!(heap_gpu_start(null), 0);
            assert_eq!(release(null), 0);
            create_constant_buffer_view(null, nowhere, 1);
            create_shader_resource_view(null, null, nowhere, 1);
            create_unordered_access_view(null, null, null, nowhere, 1);
            create_render_target_view(null, null, nowhere, 1);
            create_depth_stencil_view(null, null, nowhere, 1);
            copy_descriptors_simple(null, 1, 2, 3, 0);
            create_sampler(null, nowhere, 1);
            create_placed_shader_resource_view(null, nowhere, nowhere, 1);
            create_placed_unordered_access_view(null, nowhere, nowhere, 1);
        }
        assert_eq!(outs, [untouched; 6]);
        let device = FakeList::device();
        assert_eq!(
            unsafe { create_fence(device.this(), 0, 1, nowhere, &mut outs[2]) },
            FENCE_RESULT
        );
        assert_eq!(device.take(), vec![call(0x120, &[0, 1, 0])]);
        assert_eq!(outs[2], made(0x120));
    }

    #[test]
    fn a_method_outside_the_bridge_slots_is_reported_as_stray() {
        let fake_list = FakeList::new();
        let stray_method: unsafe extern "system" fn(*mut c_void) =
            unsafe { ListRecorder::new(fake_list.this()).method(0x1d8) };
        unsafe { stray_method(fake_list.this()) };
        assert_eq!(fake_list.take(), vec![call(STRAY, &[])]);
    }

    struct Tape(RefCell<Vec<&'static str>>);

    impl Recorder for Tape {
        unsafe fn draw_instanced(&self, _: u32, _: u32, _: u32, _: u32) {
            self.0.borrow_mut().push("draw_instanced");
        }
        unsafe fn draw_indexed_instanced(&self, _: u32, _: u32, _: u32, _: i32, _: u32) {
            self.0.borrow_mut().push("draw_indexed_instanced");
        }
        unsafe fn dispatch(&self, _: u32, _: u32, _: u32) {
            self.0.borrow_mut().push("dispatch");
        }
        unsafe fn dispatch_mesh(&self, _: u32, _: u32, _: u32) {
            self.0.borrow_mut().push("dispatch_mesh");
        }
        unsafe fn execute_indirect(&self, _: u64, _: u32, _: u64, _: u64, _: u64, _: u64) {
            self.0.borrow_mut().push("execute_indirect");
        }
        unsafe fn ia_set_primitive_topology(&self, _: u32) {
            self.0.borrow_mut().push("ia_set_primitive_topology");
        }
        unsafe fn ia_set_index_buffer(&self, _: *const IndexBufferView) {
            self.0.borrow_mut().push("ia_set_index_buffer");
        }
        unsafe fn ia_set_vertex_buffers(&self, _: u32, _: u32, _: *const VertexBufferView) {
            self.0.borrow_mut().push("ia_set_vertex_buffers");
        }
        unsafe fn om_set_stencil_ref(&self, _: u32) {
            self.0.borrow_mut().push("om_set_stencil_ref");
        }
        unsafe fn rs_set_shading_rate_image(&self, _: u64) {
            self.0.borrow_mut().push("rs_set_shading_rate_image");
        }
        unsafe fn set_pipeline_state(&self, _: u64) {
            self.0.borrow_mut().push("set_pipeline_state");
        }
        unsafe fn set_compute_root_signature(&self, _: u64) {
            self.0.borrow_mut().push("set_compute_root_signature");
        }
        unsafe fn close(&self) -> i32 {
            self.0.borrow_mut().push("close");
            0
        }
        unsafe fn reset_x(&self, _: u64, _: u64, _: u32) -> i32 {
            self.0.borrow_mut().push("reset_x");
            0
        }
        unsafe fn copy_resource_x(&self, _: u64, _: u64, _: u32) {
            self.0.borrow_mut().push("copy_resource_x");
        }
        unsafe fn barrier_groups(&self, _: u32, _: *const BarrierGroup) {
            self.0.borrow_mut().push("barrier_groups");
        }
        unsafe fn set_root_descriptor_table(&self, _: RootStage, _: u32, _: u64) {
            self.0.borrow_mut().push("set_root_descriptor_table");
        }
        unsafe fn set_root_constants(&self, _: RootStage, _: u32, _: u32, _: *const u32, _: u32) {
            self.0.borrow_mut().push("set_root_constants");
        }
        unsafe fn set_root_view(&self, _: RootStage, _: RootViewKind, _: u32, _: u64) {
            self.0.borrow_mut().push("set_root_view");
        }
    }

    #[test]
    fn the_recorder_trait_is_object_safe_and_host_implementable() {
        let tape = Tape(RefCell::new(Vec::new()));
        let recorder: &dyn Recorder = &tape;
        unsafe {
            recorder.ia_set_primitive_topology(4);
            recorder.draw_instanced(3, 1, 0, 0);
            recorder.set_root_view(RootStage::Compute, RootViewKind::Uav, 0, 0);
        }
        assert_eq!(
            tape.0.take(),
            vec![
                "ia_set_primitive_topology",
                "draw_instanced",
                "set_root_view"
            ]
        );
    }
}

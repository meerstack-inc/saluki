//! Agent Data Plane binary.

#![deny(warnings)]
#![deny(missing_docs)]

use saluki_error::GenericError;

#[cfg(all(any(target_os = "linux", target_os = "aix"), not(system_allocator)))]
#[global_allocator]
static ALLOC: saluki_common::resource_tracking::TrackingAllocator<tikv_jemallocator::Jemalloc> =
    saluki_common::resource_tracking::TrackingAllocator::new(tikv_jemallocator::Jemalloc);

#[cfg(any(not(any(target_os = "linux", target_os = "aix")), system_allocator))]
#[global_allocator]
static ALLOC: saluki_common::resource_tracking::TrackingAllocator<std::alloc::System> =
    saluki_common::resource_tracking::TrackingAllocator::new(std::alloc::System);

fn main() -> Result<(), GenericError> {
    agent_data_plane::main()
}

use std::sync::Arc;

use eframe::egui_wgpu::{WgpuSetup, WgpuSetupCreateNew};
use eframe::wgpu::{Adapter, Backends, DeviceType, Surface};

#[cfg(windows)]
const SYSTEM_BACKENDS: Backends = Backends::DX12;
#[cfg(target_os = "macos")]
const SYSTEM_BACKENDS: Backends = Backends::METAL;
#[cfg(not(any(windows, target_os = "macos")))]
const SYSTEM_BACKENDS: Backends = Backends::VULKAN.union(Backends::GL);

/// Each backend asks every graphics card for its abilities before the window can open, so only
/// those that fit the system are set up.
pub fn setup_for_system() -> WgpuSetup {
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = SYSTEM_BACKENDS.with_env();
    setup.native_adapter_selector = Some(Arc::new(select_adapter));

    WgpuSetup::CreateNew(setup)
}

fn select_adapter(adapters: &[Adapter], window: Option<&Surface<'_>>) -> Result<Adapter, String> {
    let usable = adapters.iter().filter(|adapter| window.is_none_or(|window| adapter.is_surface_supported(window)));
    let preferred = usable.min_by_key(|adapter| rank(adapter.get_info().device_type));

    preferred.cloned().ok_or_else(|| "this computer has no graphics driver that can show the window".to_string())
}

/// An integrated chip is fast enough for this window and lets the big graphics card of a laptop
/// sleep. Drawing with the processor comes last; it is what a computer without a graphics card has.
fn rank(device_type: DeviceType) -> u8 {
    match device_type {
        DeviceType::IntegratedGpu => 1,
        DeviceType::DiscreteGpu => 2,
        DeviceType::Other => 3,
        DeviceType::VirtualGpu => 4,
        DeviceType::Cpu => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_integrated_chip_comes_first_and_the_processor_last() {
        let mut found = [
            DeviceType::Cpu,
            DeviceType::VirtualGpu,
            DeviceType::Other,
            DeviceType::DiscreteGpu,
            DeviceType::IntegratedGpu,
        ];

        found.sort_by_key(|&device_type| rank(device_type));

        assert_eq!(found[0], DeviceType::IntegratedGpu);
        assert_eq!(found[4], DeviceType::Cpu);
    }
}

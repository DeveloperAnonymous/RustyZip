//! The Explorer extension behind RustyZip's right-click menu. It only builds the menu and
//! starts `rustyzip.exe`, which sits next to this DLL; no archive work happens in Explorer.
#![cfg(windows)]
// The linker asks for PRIVATE exports, which Rust cannot express; COM finds these either way.
#![allow(linker_messages)]

mod launch;
mod menu;
mod verb;

use std::ffi::c_void;

use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, S_FALSE};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::UI::Shell::IExplorerCommand;
use windows_core::{BOOL, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

use menu::RootMenu;

/// Must match the class id that the installer registers.
pub const MENU_CLASS_ID: GUID = GUID::from_u128(0x6f2c1f0e_8a57_4c5b_9d3e_52b7a1c4e90d);

#[implement(IClassFactory)]
struct MenuFactory;

impl IClassFactory_Impl for MenuFactory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, interface: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }

        let menu: IExplorerCommand = RootMenu.into();

        // SAFETY: COM hands over a valid interface id and a place to store the pointer.
        unsafe { menu.query(interface, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// # Safety
/// Called by COM with valid pointers, as documented for `DllGetClassObject`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    class_id: *const GUID,
    interface: *const GUID,
    object: *mut *mut c_void,
) -> HRESULT {
    if class_id.is_null() || interface.is_null() || object.is_null() {
        return E_POINTER;
    }

    // SAFETY: checked for null above; COM guarantees the rest.
    if unsafe { *class_id } != MENU_CLASS_ID {
        return CLASS_E_CLASSNOTAVAILABLE;
    }

    let factory: IClassFactory = MenuFactory.into();

    // SAFETY: both pointers are valid, as above.
    unsafe { factory.query(interface, object) }
}

/// Always refuses: unloading while Explorer still holds a menu object would crash it.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

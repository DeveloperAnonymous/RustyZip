use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, S_FALSE, S_OK};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECF_SEPARATORAFTER, ECS_ENABLED, ECS_HIDDEN, IEnumExplorerCommand,
    IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray, SHStrDupW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows_core::{BOOL, Error, GUID, HRESULT, HSTRING, PWSTR, Ref, Result, implement, w};

use crate::launch::{app_path, start_app};
use crate::verb::{Selection, Verb};

const MENU_TITLE: &str = "RustyZip";

/// The strings a command returns belong to Explorer, which frees them.
fn shell_string(text: &str) -> Result<PWSTR> {
    // SAFETY: the source string lives through the call, which copies it.
    unsafe { SHStrDupW(&HSTRING::from(text)) }
}

impl Selection for IShellItemArray {
    fn count(&self) -> Result<u32> {
        // SAFETY: `self` is a live COM object.
        unsafe { self.GetCount() }
    }

    fn path(&self, index: u32) -> Result<PathBuf> {
        // SAFETY: `self` is a live COM object, and the returned name is freed once copied.
        unsafe {
            let name = self.GetItemAt(index)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string();
            CoTaskMemFree(Some(name.0.cast()));

            Ok(PathBuf::from(path?))
        }
    }
}

fn selected_paths(items: Ref<IShellItemArray>) -> Result<Vec<PathBuf>> {
    let items = items.ok()?;

    (0..items.count()?).map(|index| items.path(index)).collect()
}

/// The "RustyZip" entry that opens the submenu.
#[implement(IExplorerCommand)]
pub struct RootMenu;

impl IExplorerCommand_Impl for RootMenu_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        shell_string(MENU_TITLE)
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        shell_string(&format!("{},0", app_path()?.display()))
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(crate::MENU_CLASS_ID)
    }

    fn GetState(&self, _items: Ref<IShellItemArray>, _may_be_slow: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }

    fn Invoke(&self, _items: Ref<IShellItemArray>, _context: Ref<IBindCtx>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_HASSUBCOMMANDS.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Ok(VerbList::starting_at(0).into())
    }
}

#[implement(IExplorerCommand)]
struct VerbCommand(Verb);

impl IExplorerCommand_Impl for VerbCommand_Impl {
    fn GetTitle(&self, items: Ref<IShellItemArray>) -> Result<PWSTR> {
        let title = self.0.title(items.ok()?)?.ok_or(Error::from(E_FAIL))?;

        shell_string(&title)
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Err(E_NOTIMPL.into())
    }

    fn GetState(&self, items: Ref<IShellItemArray>, _may_be_slow: BOOL) -> Result<u32> {
        let state = match self.0.applies_to(items.ok()?)? {
            true => ECS_ENABLED,
            false => ECS_HIDDEN,
        };

        Ok(state.0 as u32)
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _context: Ref<IBindCtx>) -> Result<()> {
        let started =
            selected_paths(items).map_err(io::Error::from).and_then(|selection| start_app(self.0, &selection));

        if let Err(error) = started {
            show_error(&error);
        }

        Ok(())
    }

    fn GetFlags(&self) -> Result<u32> {
        let flags = match self.0 {
            Verb::Test => ECF_SEPARATORAFTER,
            _ => ECF_DEFAULT,
        };

        Ok(flags.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

fn show_error(error: &io::Error) {
    let text = HSTRING::from(format!("RustyZip could not start: {error}"));
    // SAFETY: both strings live through the call.
    unsafe { MessageBoxW(None, &text, w!("RustyZip"), MB_OK | MB_ICONERROR) };
}

#[implement(IEnumExplorerCommand)]
struct VerbList {
    position: AtomicUsize,
}

impl VerbList {
    fn starting_at(position: usize) -> Self {
        Self { position: AtomicUsize::new(position) }
    }
}

impl IEnumExplorerCommand_Impl for VerbList_Impl {
    fn Next(&self, wanted: u32, commands: *mut Option<IExplorerCommand>, fetched: *mut u32) -> HRESULT {
        let start = self.position.load(Ordering::Relaxed);
        let mut written = 0;

        for verb in Verb::ALL.iter().skip(start).take(wanted as usize) {
            // SAFETY: the caller gives room for `wanted` commands, uninitialised, so nothing is dropped.
            unsafe { commands.add(written).write(Some(VerbCommand(*verb).into())) };
            written += 1;
        }

        self.position.store(start + written, Ordering::Relaxed);

        if !fetched.is_null() {
            // SAFETY: checked for null above.
            unsafe { fetched.write(written as u32) };
        }

        if written == wanted as usize { S_OK } else { S_FALSE }
    }

    fn Skip(&self, count: u32) -> Result<()> {
        self.position.fetch_add(count as usize, Ordering::Relaxed);

        Ok(())
    }

    fn Reset(&self) -> Result<()> {
        self.position.store(0, Ordering::Relaxed);

        Ok(())
    }

    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        Ok(VerbList::starting_at(self.position.load(Ordering::Relaxed)).into())
    }
}

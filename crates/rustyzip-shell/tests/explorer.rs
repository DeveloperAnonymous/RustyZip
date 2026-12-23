#![cfg(windows)]

use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};

use rustyzip_shell::{DllGetClassObject, MENU_CLASS_ID};
use tempfile::TempDir;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoInitializeEx, CoRegisterClassObject, CoTaskMemFree,
    IClassFactory, REGCLS_MULTIPLEUSE,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, KEY_ALL_ACCESS, REG_SZ, RegCloseKey, RegLoadAppKeyW, RegOverridePredefKey, RegSetKeyValueW,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_NORMAL, DEFCONTEXTMENU, ECS_HIDDEN, IContextMenu, IContextMenu2, IExplorerCommand, IShellFolder,
    IShellItemArray, SHBindToParent, SHCreateDefaultContextMenu, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuStringW, GetSubMenu, HMENU, MF_BYPOSITION, WM_INITMENUPOPUP,
};
use windows_core::{HSTRING, Interface, PWSTR};

fn class_factory() -> IClassFactory {
    let mut factory: *mut c_void = std::ptr::null_mut();
    unsafe {
        DllGetClassObject(&MENU_CLASS_ID, &IClassFactory::IID, &mut factory).unwrap();

        IClassFactory::from_raw(factory)
    }
}

fn create_menu() -> IExplorerCommand {
    unsafe { class_factory().CreateInstance(None).unwrap() }
}

fn shell_items(paths: &[PathBuf]) -> IShellItemArray {
    let ids: Vec<*const ITEMIDLIST> = paths
        .iter()
        .map(|path| {
            let mut id = std::ptr::null_mut();
            unsafe { SHParseDisplayName(&HSTRING::from(path.as_path()), None, &mut id, 0, None).unwrap() };
            id.cast_const()
        })
        .collect();

    unsafe { SHCreateShellItemArrayFromIDLists(&ids).unwrap() }
}

fn take_string(text: PWSTR) -> String {
    unsafe {
        let copy = text.to_string().unwrap();
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

fn visible_titles(items: &IShellItemArray) -> Vec<String> {
    let commands = unsafe { create_menu().EnumSubCommands().unwrap() };
    let mut titles = Vec::new();

    loop {
        let mut command = [None];
        let mut fetched = 0;
        let _ = unsafe { commands.Next(&mut command, Some(&mut fetched)) };
        let Some(command) = command[0].take() else {
            return titles;
        };

        let state = unsafe { command.GetState(items, true).unwrap() };
        if state != ECS_HIDDEN.0 as u32 {
            titles.push(take_string(unsafe { command.GetTitle(items).unwrap() }));
        }
    }
}

#[test]
fn explorer_sees_the_menu_for_its_selection() {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap() };
    let folder = TempDir::new().unwrap();
    let archive = folder.path().join("photos.zip");
    let note = folder.path().join("note.txt");
    fs::write(&archive, b"").unwrap();
    fs::write(&note, b"").unwrap();
    let parent = folder.path().file_name().unwrap().to_string_lossy().to_string();

    let for_archive = visible_titles(&shell_items(std::slice::from_ref(&archive)));
    assert_eq!(
        for_archive,
        [
            "Open archive",
            "Extract files...",
            "Extract here",
            "Extract to \"photos\\\"",
            "Test archive",
            "Add to archive...",
            "Add to \"photos.zip.7z\"",
            "Add to \"photos.zip.zip\"",
        ]
    );

    let for_both = visible_titles(&shell_items(&[archive, note]));
    assert_eq!(
        for_both,
        ["Add to archive...".to_string(), format!("Add to \"{parent}.7z\""), format!("Add to \"{parent}.zip\"")]
    );
}

fn write_value(root: HKEY, (key, name): (&str, &str), text: &str) {
    let data: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let size = size_of_val(data.as_slice()) as u32;
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    unsafe { RegSetKeyValueW(root, &key, &name, REG_SZ.0, Some(data.as_ptr().cast()), size).ok().unwrap() };
}

/// Registers the menu as the installer does, but in a registry file of its own that stands in
/// for HKEY_CLASSES_ROOT in this process, so the user's registry stays untouched. The shell
/// wants to see the server key, but COM ignores the stand-in and takes the registered factory.
fn register_privately(folder: &Path) -> HKEY {
    let mut root = HKEY::default();
    let file = HSTRING::from(folder.join("menu.hive").as_path());
    unsafe { RegLoadAppKeyW(&file, &mut root, KEY_ALL_ACCESS.0, 0, None).ok().unwrap() };

    let class_id = format!("{{{MENU_CLASS_ID:?}}}");
    let server = format!("CLSID\\{class_id}\\InprocServer32");
    write_value(root, (&server, ""), "rustyzip_shell.dll");
    write_value(root, (&server, "ThreadingModel"), "Apartment");
    write_value(root, ("shell\\RustyZip", "ExplorerCommandHandler"), &class_id);
    unsafe {
        CoRegisterClassObject(&MENU_CLASS_ID, &class_factory(), CLSCTX_INPROC_SERVER, REGCLS_MULTIPLEUSE).unwrap();
        RegOverridePredefKey(HKEY_CLASSES_ROOT, Some(root)).ok().unwrap();
    }

    root
}

fn menu_texts(menu: HMENU) -> Vec<String> {
    let count = unsafe { GetMenuItemCount(Some(menu)) };

    (0..count as u32)
        .map(|position| {
            let mut text = [0; 260];
            let length = unsafe { GetMenuStringW(menu, position, Some(&mut text), MF_BYPOSITION) };
            String::from_utf16_lossy(&text[..length as usize])
        })
        .collect()
}

/// Fails with administrator rights, unless the menu is registered for the whole computer.
#[test]
fn shell_context_menu_opens_the_submenu() {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap() };
    let folder = TempDir::new().unwrap();
    let archive = folder.path().join("photos.zip");
    fs::write(&archive, b"").unwrap();

    unsafe {
        let mut id = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(archive.as_path()), None, &mut id, 0, None).unwrap();
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        let parent: IShellFolder = SHBindToParent(id, Some(&mut child)).unwrap();
        let keys = [register_privately(folder.path())];
        let definition = DEFCONTEXTMENU {
            psf: std::mem::ManuallyDrop::new(Some(parent)),
            cidl: 1,
            apidl: &mut child,
            cKeys: 1,
            aKeys: keys.as_ptr(),
            ..Default::default()
        };
        let context_menu: IContextMenu = SHCreateDefaultContextMenu(&definition).unwrap();
        let menu = CreatePopupMenu().unwrap();
        context_menu.QueryContextMenu(menu, 0, 1, 0x7fff, CMF_NORMAL).unwrap();

        let position = menu_texts(menu).iter().position(|text| text == "RustyZip").expect("no RustyZip entry") as i32;
        let submenu = GetSubMenu(menu, position);
        context_menu
            .cast::<IContextMenu2>()
            .unwrap()
            .HandleMenuMsg(WM_INITMENUPOPUP, WPARAM(submenu.0 as usize), LPARAM(position as isize))
            .unwrap();

        assert_eq!(
            menu_texts(submenu),
            [
                "Open archive",
                "Extract files...",
                "Extract here",
                "Extract to \"photos\\\"",
                "Test archive",
                "",
                "Add to archive...",
                "Add to \"photos.zip.7z\"",
                "Add to \"photos.zip.zip\"",
            ]
        );
        DestroyMenu(menu).unwrap();
        RegOverridePredefKey(HKEY_CLASSES_ROOT, None).ok().unwrap();
        RegCloseKey(keys[0]).ok().unwrap();
    }
}

//! The manifest built into an app's exe (resource `SILENTIUM`, see `core\src\icon_resource.rs`): the launcher reads it
//! from an exe the user dropped on its window or chose, without starting the exe.

use std::io;
use std::path::Path;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    FindResourceW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW, LoadResource, LockResource, SizeofResource,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::catalog::Manifest;

/// MAKEINTRESOURCE(RT_RCDATA).
const RT_RCDATA: PCWSTR = PCWSTR(10 as *const u16);

struct Module(HMODULE);

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: the module was loaded by `manifest` and is released once.
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

pub fn manifest(exe: &Path) -> io::Result<Manifest> {
    Manifest::parse(&text(exe)?)
}

pub fn text(exe: &Path) -> io::Result<String> {
    let foreign = || io::Error::new(io::ErrorKind::InvalidData, "Это не приложение Silentium");
    // SAFETY: the exe is mapped as data only (nothing of it runs); the resource stays mapped while the module lives,
    // and the text is copied before it is released.
    let text = unsafe {
        let module = Module(
            LoadLibraryExW(&HSTRING::from(exe.as_os_str()), None, LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE)
                .map_err(io::Error::other)?,
        );
        let found = FindResourceW(Some(module.0), w!("SILENTIUM"), RT_RCDATA);
        if found.is_invalid() {
            return Err(foreign());
        }
        let size = SizeofResource(Some(module.0), found) as usize;
        let data = LockResource(LoadResource(Some(module.0), found).map_err(io::Error::other)?);
        if data.is_null() || size == 0 || size > 64 * 1024 {
            return Err(foreign());
        }
        String::from_utf8(std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec()).map_err(|_| foreign())?
    };
    Ok(text.trim_end_matches('\0').to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_launcher_reads_its_own_built_in_manifest() {
        // build.rs links the resource into every binary of the package, this test's too.
        let manifest = super::manifest(&std::env::current_exe().unwrap()).unwrap();
        assert_eq!(manifest.id, "silentium");
        assert!(super::manifest(std::path::Path::new(r"C:\Windows\System32\notepad.exe")).is_err());
    }
}

//! «Следить за обновлениями»: Windows starts the launcher's service copy once with every start (`--check-updates`). It
//! has no window: it looks for new versions, tells of them with a notification of Windows and ends. A click on the
//! notification opens the launcher.

use std::io;
use std::path::Path;
use std::time::Duration;

use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::core::HSTRING;

use crate::silentium::{files, manifest::shown_version, registration};
use crate::{install, remote};

/// The network may come later than the user; after the last try the next start of Windows has its turn.
const TRIES: [u64; 3] = [20, 60, 300];

pub fn on(root: &Path, current: &Path) -> io::Result<()> {
    install::place_service_copy(root, current, env!("CARGO_PKG_VERSION"))?;
    let folder = root.join("Silentium");
    let picture = folder.join("silentium.png");
    if let Some(bytes) = picture_of(include_bytes!("../assets/app.ico")) {
        files::atomic_write(&picture, bytes)?;
    }
    registration::follow_updates(&folder.join("silentium.exe"), &picture)
}

/// The largest picture of the icon that is a PNG.
fn picture_of(ico: &[u8]) -> Option<&[u8]> {
    let count = u16::from_le_bytes(ico.get(4..6)?.try_into().ok()?) as usize;
    let entries = ico.get(6..6 + count * 16)?.chunks_exact(16);
    let pictures = entries.filter_map(|entry| {
        let size = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
        let start = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
        ico.get(start..start + size).filter(|bytes| bytes.starts_with(b"\x89PNG"))
    });
    pictures.max_by_key(|bytes| bytes.len())
}

pub fn check(root: &Path) {
    for pause in TRIES {
        std::thread::sleep(Duration::from_secs(pause));
        let Ok(catalog) = remote::read() else { continue };
        let updates = remote::updates(&catalog, &install::records(root).unwrap_or_default());
        let fresh = not_told(&updates);
        if !fresh.is_empty() && notify(&fresh).is_ok() {
            tell(&updates);
            // Windows takes the notification from a program that still runs.
            std::thread::sleep(Duration::from_secs(3));
        }
        return;
    }
}

fn told_file() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Silentium\Launcher\told-updates.json"))
}

/// One version is told of once, not with every start of the computer.
fn not_told(updates: &[(String, String)]) -> Vec<(String, String)> {
    let told: Vec<(String, String)> =
        told_file().and_then(|file| std::fs::read(file).ok()).and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    updates.iter().filter(|update| !told.contains(update)).cloned().collect()
}

fn tell(updates: &[(String, String)]) {
    if let (Some(file), Ok(bytes)) = (told_file(), serde_json::to_vec(updates)) {
        let _ = file.parent().map(std::fs::create_dir_all);
        let _ = files::atomic_write(&file, &bytes);
    }
}

fn notify(updates: &[(String, String)]) -> windows::core::Result<()> {
    let (title, text) = match updates {
        [(name, version)] => (format!("Вышло обновление {name}"), format!("Новая версия: {}", shown_version(version))),
        _ => ("Вышли обновления".into(), updates.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ")),
    };
    // The names are plain (`valid_name`), so there is nothing to escape.
    let content = XmlDocument::new()?;
    content.LoadXml(&HSTRING::from(format!(
        r#"<toast activationType="protocol" launch="{}:"><visual><binding template="ToastGeneric"><text>{title}</text><text>{text}</text></binding></visual></toast>"#,
        registration::PROTOCOL
    )))?;
    let notification = ToastNotification::CreateToastNotification(&content)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(registration::NOTIFIER))?.Show(&notification)
}

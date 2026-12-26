//! The catalog from GitHub. `apps.json` of the launcher's repository names the repositories of the apps and the shared
//! components; every app tells of itself in `release.json` of its own repository. So a new version is seen as soon as
//! its app is published, and a new app as soon as it is on the list.

use std::io;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::catalog::{App, Catalog, newer};
use crate::{http, silentium};

const OWNER: &str = "https://raw.githubusercontent.com/NeePukai-Silentium";
const MAX_TEXT: u64 = 1024 * 1024;

#[derive(Deserialize)]
struct List {
    #[serde(default)]
    apps: Vec<Place>,
    #[serde(default)]
    components: Vec<Value>,
}

#[derive(Deserialize)]
struct Place {
    id: String,
    repo: String,
}

fn text(url: &str) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    http::download(url, MAX_TEXT, &mut bytes)?;
    Ok(bytes)
}

fn release(repo: &str) -> io::Result<Value> {
    // A check of the development build: the app tells of the version in this file instead, as it does itself (`update.rs`).
    if let Some(file) = silentium::config::dev_file(&format!(r"..\..\..\_{repo}\tests\release.json")) {
        return Ok(serde_json::from_slice(&std::fs::read(file)?)?);
    }
    Ok(serde_json::from_slice(&text(&format!("{OWNER}/{repo}/main/release.json"))?)?)
}

fn cache(name: &str) -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Silentium\Launcher\cache").join(name))
}

fn keep(name: &str, bytes: &[u8]) {
    let Some(path) = cache(name) else { return };
    if path.parent().is_some_and(|folder| std::fs::create_dir_all(folder).is_ok()) {
        let _ = silentium::files::atomic_write(&path, bytes);
    }
}

/// The catalog as it was read last.
pub fn cached() -> Option<Catalog> {
    Catalog::parse(&std::fs::read(cache("catalog.json")?).ok()?).ok()
}

/// Reads all the repositories at once. An app whose own file can't be read now stays as it was last time.
pub fn read() -> io::Result<Catalog> {
    let list: List = serde_json::from_slice(&text(&format!("{OWNER}/Silentium/main/apps.json"))?)?;
    let (own, apps) = std::thread::scope(|scope| {
        let own = scope.spawn(|| release("Silentium"));
        let apps: Vec<_> = list.apps.iter().map(|place| (place, scope.spawn(|| release(&place.repo)))).collect();
        let apps: Vec<_> = apps.into_iter().map(|(place, answer)| (place, answer.join().ok().and_then(Result::ok))).collect();
        (own.join().ok().and_then(Result::ok), apps)
    });
    let before: Value = cache("catalog.json").and_then(|path| serde_json::from_slice(&std::fs::read(path).ok()?).ok()).unwrap_or_default();
    let known = |id: &str| before["apps"].as_array().and_then(|apps| apps.iter().find(|app| app["id"] == id)).cloned();
    let apps: Vec<Value> = apps
        .into_iter()
        .filter_map(|(place, found)| {
            let mut app = match found.filter(|app| app["id"] == place.id.as_str()) {
                Some(app) => app,
                None => return known(&place.id),
            };
            app["demo"] = format!("{OWNER}/{}/main/demo.slint", place.repo).into();
            // One app with something wrong in it doesn't take the others along.
            serde_json::from_value::<App>(app.clone()).ok().map(|_| app)
        })
        .collect();
    let bytes = serde_json::to_vec(&json!({ "schema": 1, "apps": apps, "components": list.components, "silentium": own }))?;
    let catalog = Catalog::parse(&bytes)?;
    keep("catalog.json", &bytes);
    Ok(catalog)
}

/// The scene of an app: the one read for this version before, or from its repository.
pub fn demo(app: &App) -> io::Result<String> {
    let name = format!("demo-{}-{}.slint", app.id, app.package.version);
    if let Some(text) = cache(&name).and_then(|path| std::fs::read_to_string(path).ok()) {
        return Ok(text);
    }
    if app.demo.is_empty() {
        return Err(io::Error::other("Нет сцены"));
    }
    let bytes = text(&app.demo)?;
    let text = String::from_utf8(bytes).map_err(io::Error::other)?;
    keep(&name, text.as_bytes());
    Ok(text)
}

/// What is installed and has a newer version: the app's name and that version. The launcher itself is the last.
pub fn updates(catalog: &Catalog, installed: &silentium::apps::InstalledApps) -> Vec<(String, String)> {
    let apps = catalog.apps.iter().filter(|app| installed.get(&app.id).is_some_and(|entry| newer(&entry.version, &app.package.version)));
    let own = catalog.silentium.iter().filter(|package| newer(env!("CARGO_PKG_VERSION"), &package.version));
    apps.map(|app| (app.name.clone(), app.package.version.clone())).chain(own.map(|package| ("Silentium".into(), package.version.clone()))).collect()
}

/// `release.json` of an app: <silentium.toml> <exe> <address of the exe> <where to write> <what is new, a line each>.
/// For `Core\tools\Выпустить.ps1`.
#[cfg(feature = "dev")]
pub fn write_release(args: &[PathBuf]) -> io::Result<()> {
    use sha2::{Digest, Sha256};
    let [manifest, exe, url, target, notes] = args else { return Err(io::Error::other("Нужно пять путей")) };
    let mut release: Value = serde_json::to_value(toml::from_str::<toml::Value>(&std::fs::read_to_string(manifest)?).map_err(io::Error::other)?)?;
    let bytes = std::fs::read(exe)?;
    let fields = release.as_object_mut().ok_or_else(|| io::Error::other("Не манифест"))?;
    if let Some(Value::Object(store)) = fields.remove("store") {
        fields.extend(store);
    }
    for needless in ["demo", "exe", "optional"] {
        fields.remove(needless);
    }
    let notes = std::fs::read_to_string(notes)?;
    let notes: Vec<&str> = notes.lines().map(|line| line.trim_start_matches(['\u{feff}', '-', ' ']).trim()).filter(|line| !line.is_empty()).collect();
    fields.insert("notes".into(), notes.into());
    fields.insert("url".into(), url.to_string_lossy().into());
    fields.insert("size".into(), bytes.len().into());
    fields.insert("sha256".into(), Sha256::digest(&bytes).iter().map(|byte| format!("{byte:02x}")).collect::<String>().into());
    serde_json::from_value::<App>(release.clone())?;
    std::fs::write(target, serde_json::to_string_pretty(&release)? + "\n")
}

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError, TryLockError};

use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::catalog::{self, App, Catalog, Manifest, Package};
use crate::silentium::install_self::{lock, record, write_records};
pub use crate::silentium::install_self::records;
use crate::silentium::{apps, files};

static NEXT: AtomicU64 = AtomicU64::new(0);
const MANAGED_COMPONENT: &str = ".silentium-component";

/// Installs or updates an app. Several may go at the same time: they wait for each other only to change what is
/// installed. `progress`: 0..1 while the files are downloaded, below zero when how much is left isn't known.
pub fn apply(root: &Path, base: Option<&Path>, catalog: &Catalog, app: &App, progress: &dyn Fn(f32)) -> io::Result<()> {
    plain_directory(root, true)?;
    let root = root.canonicalize()?;
    let target = root.join(&app.name);
    let vacant = |installed: &apps::InstalledApps| {
        plain_directory(&target, false)?;
        if target.exists() && !installed.get(&app.id).is_some_and(|entry| root.join(&entry.exe) == target.join(format!("{}.exe", app.id))) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Папка приложения уже существует"));
        }
        Ok(())
    };
    vacant(&records(&root)?)?;

    let shared = root.join("Shared");
    let component = |id: &str| {
        let item = catalog.components.iter().find(|item| item.id == id);
        item.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("Нет компонента {id}")))
    };
    let mut size = app.package.size;
    for id in app.components.iter().filter(|id| !shared.join(id).is_dir()) {
        size += component(id)?.package.size;
    }
    let part_of = |before: u64, package: &Package, part: f32| (before as f32 + package.size as f32 * part) / size.max(1) as f32;

    let stage = Stage::create(&root)?;
    extract(base, &app.package, &stage.path.join("app"), &|part| progress(part_of(0, &app.package, part)))?;
    let prepared = stage.path.join("app");
    let manifest = read_manifest(&prepared)?;
    if manifest.id != app.id
        || manifest.name != app.name
        || manifest.version != app.package.version
        || manifest.components != app.components
        || !prepared.join(&manifest.exe).is_file()
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Манифест архива расходится с каталогом"));
    }

    // Two apps may need the same component: the second one waits until the first is done and finds it in place.
    static COMPONENTS: Mutex<()> = Mutex::new(());
    let _turn = match COMPONENTS.try_lock() {
        _ if manifest.components.is_empty() => None,
        Ok(turn) => Some(turn),
        Err(TryLockError::Poisoned(turn)) => Some(turn.into_inner()),
        Err(TryLockError::WouldBlock) => {
            progress(-1.0);
            Some(COMPONENTS.lock().unwrap_or_else(PoisonError::into_inner))
        }
    };
    let own = |id: &str| stage.path.join(format!("component-{id}"));
    let mut before = app.package.size;
    let _lock = loop {
        for id in &manifest.components {
            plain_directory(&shared, true)?;
            plain_directory(&shared.join(id), false)?;
            if shared.join(id).is_dir() || own(id).is_dir() {
                continue;
            }
            let package = &component(id)?.package;
            extract(base, package, &own(id), &|part| progress(part_of(before, package, part).min(1.0)))?;
            files::atomic_create(&own(id).join(MANAGED_COMPONENT), id.as_bytes())?;
            before += package.size;
        }
        let lock = locked(&root)?.1;
        // The last app that used a component may have been removed meanwhile, and the component with it.
        if manifest.components.iter().all(|id| shared.join(id).is_dir() || own(id).is_dir()) {
            break lock;
        }
    };
    progress(-1.0);
    let mut installed = records(&root)?;
    vacant(&installed)?;
    let mut components = ComponentChanges::default();
    for id in manifest.components.iter().filter(|id| !shared.join(id).is_dir()) {
        fs::rename(own(id), shared.join(id))?;
        components.added.push(shared.join(id));
    }

    let previous = stage.path.join("previous");
    if target.exists() {
        require_closed(&target.join(&manifest.exe))?;
        fs::rename(&target, &previous)?;
    }
    if let Err(error) = fs::rename(&prepared, &target) {
        restore(&stage, &previous, &target)?;
        return Err(error);
    }
    record(&mut installed, &manifest, Path::new(&manifest.name).join(&manifest.exe));
    if let Err(error) = write_records(&root, &installed) {
        if let Err(rollback) = fs::rename(&target, &prepared) {
            stage.keep.set(true);
            return Err(io::Error::other(format!("{error}. Откат не удался: {rollback}")));
        }
        restore(&stage, &previous, &target)?;
        return Err(error);
    }
    components.committed = true;
    Ok(())
}

pub fn uninstall(root: &Path, app: &App) -> io::Result<()> {
    let (root, _lock) = locked(root)?;
    let mut installed = records(&root)?;
    let executable = Path::new(&app.name).join(format!("{}.exe", app.id));
    if installed.get(&app.id).is_none_or(|entry| entry.exe != executable) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "Приложение не зарегистрировано в выбранной папке"));
    }
    let target = root.join(&app.name);
    plain_directory(&target, false)?;
    let manifest = read_manifest(&target)?;
    if manifest.id != app.id || manifest.name != app.name {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Приложение на диске не совпадает с записью"));
    }
    require_closed(&target.join(&manifest.exe))?;
    let stage = Stage::create(&root)?;
    let previous = stage.path.join("previous");
    fs::rename(&target, &previous)?;
    installed.remove(&app.id);
    let mut retired = RetiredComponents::new(&stage);
    if let Err(error) = retired.take_unused(&root, &installed, &manifest.components) {
        restore(&stage, &previous, &target)?;
        return Err(error);
    }
    if let Err(error) = write_records(&root, &installed) {
        restore(&stage, &previous, &target)?;
        return Err(error);
    }
    retired.committed = true;
    Ok(())
}

fn read_manifest(dir: &Path) -> io::Result<Manifest> {
    let source = dir.join("silentium.toml");
    let metadata = fs::symlink_metadata(&source)?;
    if !metadata.is_file() || reparse(&metadata) || metadata.len() > 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Некорректный файл манифеста"));
    }
    Manifest::parse(&fs::read_to_string(source)?)
}

fn require_closed(exe: &Path) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(exe)
        .map(drop)
        .map_err(|error| io::Error::other(format!("Закройте приложение или проверьте доступ к файлу: {error}")))
}

pub fn installed_manifest(root: &Path, id: &str) -> io::Result<Manifest> {
    let records = records(root)?;
    let entry = records.get(id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Приложение не установлено"))?;
    if entry.exe.is_absolute() {
        // Where the user pointed the launcher to: the manifest built into the exe.
        let manifest = crate::embedded::manifest(&entry.exe)?;
        return if manifest.id == id { Ok(manifest) } else { Err(io::Error::other("Манифест не совпадает с установленным приложением")) };
    }
    owned_manifest(root, id, entry)
}

/// The records, with the apps found in the folders of the root that `installed.toml` doesn't know yet (an app put
/// there by hand or by a launcher of another computer): they are written down.
pub fn discover(root: &Path) -> io::Result<apps::InstalledApps> {
    let installed = records(root)?;
    let Ok(entries) = fs::read_dir(root) else { return Ok(installed) };
    let mut found = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let folder = entry.path();
        let Some(name) = folder.file_name().and_then(|name| name.to_str()).map(str::to_string) else { continue };
        if matches!(name.as_str(), "Shared" | "Silentium") || name.starts_with('.') || !folder.is_dir() {
            continue;
        }
        let Ok(manifest) = read_manifest(&folder) else { continue };
        if manifest.name != name || installed.contains_key(&manifest.id) || !folder.join(&manifest.exe).is_file() {
            continue;
        }
        found.push(manifest);
    }
    if found.is_empty() {
        return Ok(installed);
    }
    let (root, _lock) = locked(root)?;
    let mut installed = records(&root)?;
    for manifest in found {
        if !installed.contains_key(&manifest.id) {
            record(&mut installed, &manifest, Path::new(&manifest.name).join(&manifest.exe));
        }
    }
    write_records(&root, &installed)?;
    Ok(installed)
}

/// An app the user pointed to (chose or dropped its exe): its built-in manifest says which one it is. In its folder of
/// the root it is recorded as usual, anywhere else by its full path; the exe stays where it is.
pub fn adopt(root: &Path, exe: &Path) -> io::Result<Manifest> {
    let exe = exe.canonicalize()?;
    let manifest = crate::embedded::manifest(&exe)?;
    let (root, _lock) = locked(root)?;
    let own = root.join(&manifest.name).join(&manifest.exe);
    let recorded = if own.canonicalize().ok().as_deref() == Some(exe.as_path()) { Path::new(&manifest.name).join(&manifest.exe) } else { exe };
    let mut installed = records(&root)?;
    record(&mut installed, &manifest, recorded);
    write_records(&root, &installed)?;
    Ok(manifest)
}

/// The formats of an installed app the user turned off (`InstalledApp`).
pub fn turn_off_formats(root: &Path, id: &str, off: Vec<String>, open_with_off: Vec<String>) -> io::Result<()> {
    let (root, _lock) = locked(root)?;
    let mut installed = records(&root)?;
    let app = installed.get_mut(id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Приложение не установлено"))?;
    app.formats_off = off;
    app.open_with_off = open_with_off;
    write_records(&root, &installed)
}

/// An app outside the root is only forgotten: its files are the user's.
pub fn forget(root: &Path, id: &str) -> io::Result<()> {
    let (root, _lock) = locked(root)?;
    let mut installed = records(&root)?;
    installed.remove(id);
    write_records(&root, &installed)
}

fn owned_manifest(root: &Path, id: &str, entry: &apps::InstalledApp) -> io::Result<Manifest> {
    let relative = &entry.exe;
    let exe_name = format!("{id}.exe");
    if relative.components().count() != 2
        || !relative.components().all(valid_part)
        || relative.file_name().and_then(|name| name.to_str()) != Some(exe_name.as_str())
    {
        return Err(io::Error::other("Некорректная запись установленного приложения"));
    }
    let parent = relative.parent().expect("checked relative package path");
    let directory = root.join(parent);
    plain_directory(&directory, false)?;
    let manifest = read_manifest(&directory)?;
    if manifest.id != id || Path::new(&manifest.name) != parent {
        return Err(io::Error::other("Манифест не совпадает с установленным приложением"));
    }
    Ok(manifest)
}

/// The launcher's service copy, `<root>\Silentium\silentium.exe`: the line of «Приложения» in Windows calls it to remove
/// an app (`--uninstall <id>`). Silentium itself is one file the user keeps where they like; the copy is put there
/// silently with the first app and replaced by a newer launcher (`version.txt` next to it says which it is).
pub fn place_service_copy(root: &Path, current: &Path, version: &str) -> io::Result<()> {
    let (root, _lock) = locked(root)?;
    let directory = root.join("Silentium");
    plain_directory(&directory, true)?;
    let exe = directory.join("silentium.exe");
    let stamp = directory.join("version.txt");
    if exe.is_file() {
        if current.canonicalize().ok() == exe.canonicalize().ok() {
            return Ok(());
        }
        let recorded = fs::read_to_string(&stamp).unwrap_or_default();
        if !recorded.trim().is_empty() && !catalog::newer(recorded.trim(), version) {
            return Ok(());
        }
    }
    let bytes = fs::read(current)?;
    let previous = directory.join("silentium.old.exe");
    if exe.is_file() {
        // A running copy can't be overwritten, but it can be renamed.
        let _ = fs::remove_file(&previous);
        fs::rename(&exe, &previous)?;
    }
    if let Err(error) = files::atomic_write(&exe, &bytes) {
        if previous.is_file() {
            let _ = fs::rename(&previous, &exe);
        }
        return Err(error);
    }
    files::atomic_write(&stamp, version.as_bytes())?;
    let _ = fs::remove_file(&previous);
    Ok(())
}

/// No app is left: the service copy goes too, with the records and the folders once they are empty. A copy that is
/// running (Windows asked it to remove the last app) is removed by `cmd` a moment after it exits.
pub fn retire_service_copy(root: &Path, current: &Path) -> io::Result<()> {
    let (_, lock) = locked(root)?;
    if !records(root)?.is_empty() {
        return Ok(());
    }
    let directory = root.join("Silentium");
    let exe = directory.join("silentium.exe");
    for file in [directory.join("version.txt"), directory.join("silentium.png"), directory.join("silentium.old.exe"), root.join("installed.toml")] {
        let _ = fs::remove_file(file);
    }
    drop(lock);
    let _ = fs::remove_file(root.join(".install.lock"));
    if exe.is_file() && current.canonicalize().ok() == exe.canonicalize().ok() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // `rd` without /s removes only empty folders.
        let line = format!(
            r#"/d /s /c "ping -n 3 127.0.0.1 >nul & del /f /q "{}" & rd "{}" & rd "{}"""#,
            exe.display(),
            directory.display(),
            root.display()
        );
        std::process::Command::new("cmd").raw_arg(line).creation_flags(CREATE_NO_WINDOW).spawn()?;
        return Ok(());
    }
    let _ = fs::remove_file(&exe);
    let _ = fs::remove_dir(&directory);
    let _ = fs::remove_dir(root);
    Ok(())
}

/// The launcher that was replaced by an update: next to the running one, removed at the next start.
pub fn old_launcher(current: &Path) -> PathBuf {
    current.with_extension("old.exe")
}

/// Updates the running launcher where it lies (the user's single file) and starts the new one with `restart`; on
/// failure the old one is put back.
pub fn update_self(
    root: &Path,
    base: Option<&Path>,
    package: &Package,
    current: &Path,
    progress: &dyn Fn(f32),
    restart: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let (root, _lock) = locked(root)?;
    let metadata = fs::symlink_metadata(current)?;
    if !metadata.is_file() || reparse(&metadata) {
        return Err(io::Error::other("Некорректный файл Silentium"));
    }
    let stage = Stage::create(&root)?;
    let prepared = stage.path.join("launcher");
    extract(base, package, &prepared, progress)?;
    let manifest = read_manifest(&prepared)?;
    if manifest.id != "silentium" || manifest.name != "Silentium" || manifest.version != package.version {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Обновление Silentium расходится с каталогом"));
    }
    let candidate = prepared.join(&manifest.exe);
    if !candidate.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "В архиве отсутствует Silentium"));
    }
    let previous = old_launcher(current);
    let _ = fs::remove_file(&previous);
    fs::rename(current, &previous)?;
    if let Err(error) = fs::copy(&candidate, current) {
        let _ = fs::remove_file(current);
        fs::rename(&previous, current)?;
        return Err(error);
    }
    if let Err(error) = restart(current) {
        fs::remove_file(current)?;
        fs::rename(&previous, current)?;
        return Err(error);
    }
    Ok(())
}

pub fn clear_old_launcher(current: &Path) -> io::Result<()> {
    let previous = old_launcher(current);
    match fs::symlink_metadata(&previous) {
        Ok(metadata) if metadata.is_file() && !reparse(&metadata) => fs::remove_file(previous),
        Ok(_) => Err(io::Error::other("Некорректный файл предыдущей версии Silentium")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// The root, checked, and its lock.
fn locked(root: &Path) -> io::Result<(PathBuf, File)> {
    plain_directory(root, true)?;
    let root = root.canonicalize()?;
    if let Ok(meta) = fs::symlink_metadata(root.join(".install.lock"))
        && (!meta.is_file() || reparse(&meta))
    {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Некорректная блокировка установки"));
    }
    let lock = lock(&root)?;
    Ok((root, lock))
}

fn plain_directory(path: &Path, create: bool) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !reparse(&meta) => Ok(()),
        Ok(_) => Err(io::Error::new(io::ErrorKind::PermissionDenied, "Ожидалась обычная папка")),
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => fs::create_dir_all(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_attributes() & 0x400 != 0
}

struct Stage {
    path: PathBuf,
    keep: std::cell::Cell<bool>,
}

impl Stage {
    fn create(root: &Path) -> io::Result<Self> {
        let staging = root.join(".staging");
        plain_directory(&staging, true)?;
        loop {
            let path = staging.join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path, keep: std::cell::Cell::new(false) }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.keep.get() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[derive(Default)]
struct ComponentChanges {
    added: Vec<PathBuf>,
    committed: bool,
}

impl Drop for ComponentChanges {
    fn drop(&mut self) {
        if !self.committed {
            for path in &self.added {
                let _ = fs::remove_dir_all(path);
            }
        }
    }
}

struct RetiredComponents<'a> {
    stage: &'a Stage,
    moved: Vec<(PathBuf, PathBuf)>,
    committed: bool,
}

impl<'a> RetiredComponents<'a> {
    fn new(stage: &'a Stage) -> Self {
        Self { stage, moved: Vec::new(), committed: false }
    }

    fn take_unused(&mut self, root: &Path, installed: &apps::InstalledApps, candidates: &[String]) -> io::Result<()> {
        if candidates.is_empty() {
            return Ok(());
        }
        let shared = root.join("Shared");
        plain_directory(&shared, false)?;
        let mut used = std::collections::BTreeSet::new();
        for (id, entry) in installed {
            let Ok(manifest) = owned_manifest(root, id, entry) else {
                return Ok(());
            };
            used.extend(manifest.components);
        }
        for id in candidates {
            if used.contains(id) {
                continue;
            }
            let source = shared.join(id);
            plain_directory(&source, false)?;
            let marker = source.join(MANAGED_COMPONENT);
            let Ok(metadata) = fs::symlink_metadata(&marker) else { continue };
            if !metadata.is_file() || reparse(&metadata) || metadata.len() != id.len() as u64 || fs::read(&marker)? != id.as_bytes() {
                continue;
            }
            let stored = self.stage.path.join(format!("unused-{id}"));
            fs::rename(&source, &stored)?;
            self.moved.push((stored, source));
        }
        Ok(())
    }
}

impl Drop for RetiredComponents<'_> {
    fn drop(&mut self) {
        if !self.committed {
            for (stored, source) in self.moved.iter().rev() {
                if fs::rename(stored, source).is_err() {
                    self.stage.keep.set(true);
                }
            }
        }
    }
}

fn restore(stage: &Stage, previous: &Path, target: &Path) -> io::Result<()> {
    if previous.exists()
        && let Err(error) = fs::rename(previous, target)
    {
        stage.keep.set(true);
        return Err(io::Error::other(format!("Откат не удался, предыдущая версия в {}: {error}", previous.display())));
    }
    Ok(())
}

fn local_archive(base: &Path, package: &Package) -> io::Result<File> {
    let filename = Path::new(&package.url);
    if filename.is_absolute() || filename.components().any(|part| !matches!(part, Component::Normal(_))) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Каталог должен ссылаться на локальный ZIP внутри папки каталога"));
    }
    let path = base.join(filename).canonicalize()?;
    if !path.starts_with(base) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "ZIP вне папки каталога"));
    }
    OpenOptions::new().read(true).share_mode(1).open(path)
}

/// A download that tells how far it is, 0..1.
struct Told<'a> {
    file: &'a mut File,
    size: u64,
    done: u64,
    progress: &'a dyn Fn(f32),
}

impl Write for Told<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.file.write(bytes)?;
        let before = self.done * 200 / self.size;
        self.done += count as u64;
        if self.done * 200 / self.size != before {
            (self.progress)(self.done as f32 / self.size as f32);
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Downloads the package, checks it and lays its files into `destination`: those of a zip, or an exe with its manifest.
fn extract(base: Option<&Path>, package: &Package, destination: &Path, progress: &dyn Fn(f32)) -> io::Result<()> {
    if package.size == 0 || package.size > 2 * 1024 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Некорректный размер файла в каталоге"));
    }
    let mut input = if let Some(base) = base {
        local_archive(base, package)?
    } else {
        let mut download =
            OpenOptions::new().read(true).write(true).create_new(true).share_mode(0).open(destination.with_extension("download"))?;
        crate::http::download(&package.url, package.size, Told { file: &mut download, size: package.size, done: 0, progress })?;
        download.seek(SeekFrom::Start(0))?;
        download
    };
    if input.metadata()?.len() != package.size {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Размер файла не совпадает с каталогом"));
    }
    let mut sha = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        sha.update(&buffer[..count]);
    }
    let digest: String = sha.finalize().iter().map(|value| format!("{value:02x}")).collect();
    if !digest.eq_ignore_ascii_case(&package.sha256) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Контрольная сумма SHA-256 не совпадает"));
    }
    input.seek(SeekFrom::Start(0))?;
    if package.url.to_ascii_lowercase().ends_with(".exe") {
        fs::create_dir(destination)?;
        let exe = destination.join("app.exe");
        io::copy(&mut input, &mut OpenOptions::new().create_new(true).write(true).open(&exe)?)?;
        let text = crate::embedded::text(&exe)?;
        let manifest = Manifest::parse(&text)?;
        fs::rename(&exe, destination.join(&manifest.exe))?;
        return files::atomic_create(&destination.join("silentium.toml"), text.as_bytes());
    }
    let mut zip = ZipArchive::new(input)?;
    if zip.len() > 8192 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Слишком много файлов в архиве"));
    }
    fs::create_dir(destination)?;
    let mut total = 0u64;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let name = entry
            .enclosed_name()
            .filter(|name| name.components().all(valid_part))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Недопустимый путь в ZIP"))?;
        if entry.is_symlink() || entry.name()?.split(['/', '\\']).any(|part| matches!(part, "." | "..")) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Недопустимый элемент в ZIP"));
        }
        let target = destination.join(name);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        let size = entry.size();
        total = total.saturating_add(size);
        if total > 4 * 1024 * 1024 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Архив слишком большой после распаковки"));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new().create_new(true).write(true).open(target)?;
        if io::copy(&mut entry.by_ref().take(size + 1), &mut output)? != size {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Размер файла в ZIP не совпадает"));
        }
    }
    Ok(())
}

fn valid_part(part: Component<'_>) -> bool {
    if let Component::Normal(name) = part
        && let Some(name) = name.to_str()
    {
        !catalog::reserved(name)
            && !name.ends_with(['.', ' '])
            && !name.chars().any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn launcher_update_replaces_the_running_file_and_restores_it_on_restart_failure() {
        let temp = std::env::temp_dir().join(format!("silentium-update-{}", std::process::id()));
        fs::create_dir(&temp).unwrap();
        let base = temp.canonicalize().unwrap();
        let root = base.join("install");
        let current = base.join("Downloads").join("Silentium.exe");
        fs::create_dir(current.parent().unwrap()).unwrap();
        fs::write(&current, b"old version").unwrap();
        // The service copy for Windows' «remove»: put once, kept while it is as new.
        place_service_copy(&root, &current, "0.1.0").unwrap();
        let service = root.join("Silentium").join("silentium.exe");
        assert_eq!(fs::read(&service).unwrap(), b"old version");
        fs::write(&current, b"rebuilt").unwrap();
        place_service_copy(&root, &current, "0.1.0").unwrap();
        assert_eq!(fs::read(&service).unwrap(), b"old version");
        place_service_copy(&root, &current, "0.1.1").unwrap();
        assert_eq!(fs::read(&service).unwrap(), b"rebuilt");
        fs::write(&current, b"old version").unwrap();

        let zip_path = base.join("silentium.zip");
        let mut zip = zip::ZipWriter::new(File::create(&zip_path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("silentium.exe", options).unwrap();
        zip.write_all(b"new version").unwrap();
        zip.start_file("silentium.toml", options).unwrap();
        zip.write_all(b"id='silentium'\nname='Silentium'\nversion='0.2.0'\nexe='silentium.exe'").unwrap();
        drop(zip.finish().unwrap());
        let bytes = fs::read(&zip_path).unwrap();
        let package = Package {
            version: "0.2.0".into(),
            url: "silentium.zip".into(),
            size: bytes.len() as u64,
            sha256: Sha256::digest(&bytes).iter().map(|value| format!("{value:02x}")).collect(),
        };
        assert!(update_self(&root, Some(&base), &package, &current, &|_| {}, |_| Err(io::Error::other("failed to start"))).is_err());
        assert_eq!(fs::read(&current).unwrap(), b"old version");
        assert!(!old_launcher(&current).exists());
        update_self(&root, Some(&base), &package, &current, &|_| {}, |exe| {
            assert_eq!(fs::read(exe)?, b"new version");
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(old_launcher(&current)).unwrap(), b"old version");
        clear_old_launcher(&current).unwrap();
        assert!(!old_launcher(&current).exists());

        // The last app is gone: so is the service copy.
        retire_service_copy(&root, &current).unwrap();
        assert!(!service.exists());
        fs::remove_dir_all(temp).unwrap();
    }
    #[test]
    fn shared_components_stay_until_their_last_user_and_ignore_manual_installs() {
        let temp = std::env::temp_dir().join(format!("silentium-shared-{}", std::process::id()));
        fs::create_dir(&temp).unwrap();
        let root = temp.canonicalize().unwrap();
        let path = root.join("Shared/ffmpeg");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(MANAGED_COMPONENT), b"ffmpeg").unwrap();
        let manual = root.join("Shared/whisper");
        fs::create_dir(&manual).unwrap();
        let app = root.join("Vision");
        fs::create_dir(&app).unwrap();
        fs::write(app.join("silentium.toml"), "id='vision'\nname='Vision'\nversion='0.1.0'\nexe='vision.exe'\ncomponents=['ffmpeg']")
            .unwrap();
        let mut installed = apps::InstalledApps::new();
        installed
            .insert("vision".into(), apps::InstalledApp { version: "0.1.0".into(), exe: "Vision/vision.exe".into(), ..Default::default() });
        let candidates = ["ffmpeg".into(), "whisper".into()];
        {
            let stage = Stage::create(&root).unwrap();
            let mut retired = RetiredComponents::new(&stage);
            retired.take_unused(&root, &installed, &candidates).unwrap();
            assert!(path.exists());
            installed.clear();
            retired.take_unused(&root, &installed, &candidates).unwrap();
            assert!(!path.exists());
            assert!(manual.exists());
        }
        assert!(path.exists());
        {
            let stage = Stage::create(&root).unwrap();
            let mut retired = RetiredComponents::new(&stage);
            retired.take_unused(&root, &installed, &candidates).unwrap();
            retired.committed = true;
        }
        assert!(!path.exists());
        assert!(manual.exists());
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn apps_go_at_the_same_time_and_share_a_component() {
        fn packed(archive: &Path, files: &[(&str, &str)]) -> String {
            let mut zip = zip::ZipWriter::new(File::create(archive).unwrap());
            for (name, text) in files {
                zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
            let bytes = fs::read(archive).unwrap();
            let sha: String = Sha256::digest(&bytes).iter().map(|value| format!("{value:02x}")).collect();
            format!(r#""url":"{}","sha256":"{sha}","size":{}"#, archive.file_name().unwrap().to_str().unwrap(), bytes.len())
        }
        let temp = std::env::temp_dir().join(format!("silentium-together-{}", std::process::id()));
        fs::create_dir(&temp).unwrap();
        let base = temp.canonicalize().unwrap();
        let root = base.join("install");
        let tool = packed(&base.join("tool.zip"), &[("tool.exe", "tool")]);
        let catalog: Catalog =
            serde_json::from_str(&format!(r#"{{"schema":1,"apps":[],"components":[{{"id":"tool","version":"1.0",{tool}}}]}}"#)).unwrap();
        let apps: Vec<App> = ["One", "Two", "Three", "Four"]
            .iter()
            .map(|name| {
                let id = name.to_lowercase();
                let manifest = format!("id='{id}'\nname='{name}'\nversion='0.1.0'\nexe='{id}.exe'\ncomponents=['tool']");
                let package = packed(&base.join(format!("{id}.zip")), &[(&format!("{id}.exe"), "app"), ("silentium.toml", &manifest)]);
                serde_json::from_str(&format!(
                    r#"{{"id":"{id}","name":"{name}","tagline":"т","summary":"т","version":"0.1.0","stage":"nigredo","components":["tool"],{package}}}"#
                ))
                .unwrap()
            })
            .collect();
        std::thread::scope(|scope| {
            for app in &apps {
                scope.spawn(|| apply(&root, Some(&base), &catalog, app, &|_| {}).unwrap());
            }
        });
        assert_eq!(records(&root).unwrap().len(), apps.len());
        assert_eq!(fs::read(root.join(r"Shared\tool\tool.exe")).unwrap(), b"tool");
        std::thread::scope(|scope| {
            for app in &apps {
                scope.spawn(|| uninstall(&root, app).unwrap());
            }
        });
        assert!(records(&root).unwrap().is_empty());
        assert!(!root.join(r"Shared\tool").exists());
        assert_eq!(fs::read_dir(root.join(".staging")).unwrap().count(), 0);
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn local_install_update_reject_bad_hash_and_uninstall() {
        let temp = std::env::temp_dir().join(format!("silentium-install-{}", std::process::id()));
        fs::create_dir(&temp).unwrap();
        let base = temp.canonicalize().unwrap();
        let root = base.join("install");
        let archive = base.join("pictora.zip");
        let catalog: Catalog = serde_json::from_str(r#"{"schema":1,"apps":[]}"#).unwrap();
        let mut app: App = serde_json::from_str(
            r#"{
            "id":"pictora","name":"Pictora","tagline":"Просмотр фото","summary":"Просмотр",
            "version":"0.1.0","stage":"nigredo","url":"pictora.zip","sha256":"","size":0
        }"#,
        )
        .unwrap();
        for version in ["0.1.0", "0.2.0"] {
            {
                let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
                let options = zip::write::SimpleFileOptions::default();
                zip.start_file("pictora.exe", options).unwrap();
                zip.write_all(version.as_bytes()).unwrap();
                zip.start_file("silentium.toml", options).unwrap();
                zip.write_all(format!("id='pictora'\nname='Pictora'\nversion='{version}'\nexe='pictora.exe'").as_bytes()).unwrap();
                zip.finish().unwrap();
            }
            let bytes = fs::read(&archive).unwrap();
            app.package.version = version.into();
            app.package.size = bytes.len() as u64;
            app.package.sha256 = Sha256::digest(&bytes).iter().map(|value| format!("{value:02x}")).collect();
            apply(&root, Some(&base), &catalog, &app, &|_| {}).unwrap();
            assert_eq!(fs::read(root.join("Pictora/pictora.exe")).unwrap(), version.as_bytes());
        }
        app.package.sha256 = "bad".into();
        assert!(apply(&root, Some(&base), &catalog, &app, &|_| {}).is_err());
        assert_eq!(records(&root).unwrap()["pictora"].version, "0.2.0-nigredo");
        assert_eq!(fs::read(root.join("Pictora/pictora.exe")).unwrap(), b"0.2.0");
        uninstall(&root, &app).unwrap();
        assert!(!root.join("Pictora").exists());
        assert!(records(&root).unwrap().is_empty());
        fs::remove_dir_all(temp).unwrap();
    }
}

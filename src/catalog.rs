//! What there is to install: put together from the repositories of the apps (`remote.rs`) or read from a folder.

use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use crate::silentium::manifest::{FileType, Manifest, Stage, newer, reserved, valid_id, valid_name, version};

#[derive(Clone, Debug, Deserialize)]
pub struct Package {
    /// With its stage: `0.5.0-albedo`.
    pub version: String,
    /// An exe or a zip.
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

impl Package {
    pub fn stable(&self) -> bool {
        version(&self.version).is_some_and(|(_, stage)| stage == Stage::Rubedo)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct App {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub summary: String,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub scenarios: Vec<String>,
    /// What is new in the version.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Where the scene of the app's page is.
    #[serde(default)]
    pub demo: String,
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub file_types: Vec<FileType>,
    #[serde(default)]
    pub order: u32,
    #[serde(flatten)]
    pub package: Package,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Component {
    pub id: String,
    #[serde(flatten)]
    pub package: Package,
}

#[derive(Debug, Deserialize)]
pub struct Catalog {
    pub schema: u32,
    #[serde(default)]
    pub apps: Vec<App>,
    #[serde(default)]
    pub components: Vec<Component>,
    #[serde(default)]
    pub silentium: Option<Package>,
}

impl App {
    /// An installed app the catalog doesn't list (or there is no catalog): what its manifest says.
    pub fn from_manifest(manifest: Manifest) -> Self {
        Self {
            id: manifest.id,
            name: manifest.name,
            tagline: manifest.store.tagline,
            summary: manifest.store.summary,
            features: manifest.store.features,
            scenarios: manifest.store.scenarios,
            notes: Vec::new(),
            demo: String::new(),
            components: manifest.components,
            file_types: manifest.file_types,
            order: manifest.store.order,
            package: Package { version: manifest.version, url: String::new(), sha256: String::new(), size: 0 },
        }
    }
}

impl Catalog {
    pub fn open(path: &Path) -> io::Result<(Self, PathBuf)> {
        let path = if path.is_dir() { path.join("catalog.json") } else { path.to_path_buf() }.canonicalize()?;
        let text = std::fs::read_to_string(&path)?;
        Ok((Self::parse(text.as_bytes())?, path.parent().expect("absolute catalog path").to_path_buf()))
    }

    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        let catalog: Self = serde_json::from_slice(bytes)?;
        if catalog.schema != 1 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Неизвестная версия каталога"));
        }
        let mut ids = std::collections::BTreeSet::new();
        for app in &catalog.apps {
            if !valid_id(&app.id) || !valid_name(&app.name) || !ids.insert(&app.id) || version(&app.package.version).is_none() {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Некорректное приложение в каталоге"));
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        for component in &catalog.components {
            if !valid_id(&component.id) || !ids.insert(&component.id) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Некорректный компонент в каталоге"));
            }
        }
        Ok(catalog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifest_and_catalog_shape() {
        let contents = "id='pictora'\nname='Pictora'\nversion='0.1.0'\nexe='pictora.exe'\nprovides=['image.view']";
        let manifest = Manifest::parse(contents).unwrap();
        assert_eq!(manifest.provides, ["image.view"]);
        assert!(Manifest::parse(&contents.replace("pictora.exe", "../pictora.exe")).is_err());
        let catalog: Catalog = serde_json::from_str(r#"{"schema":1,"apps":[],"components":[]}"#).unwrap();
        assert_eq!(catalog.schema, 1);
    }
}

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::manifest::{build_manifest, Manifest};
use crate::paths::{decoded_parts, resolve_under, RequestError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub modified: SystemTime,
}

impl FileStamp {
    pub fn from_meta(meta: &fs::Metadata) -> Self {
        Self {
            size: meta.len(),
            modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        }
    }
}

#[derive(Clone)]
pub struct OverlayFile {
    pub path: PathBuf,
    pub stamp: FileStamp,
    pub mtime: i64,
}

pub struct LocalAssets {
    pub wasm: PathBuf,
    pub data: PathBuf,
    pub module_stamp: FileStamp,
    pub font_files: HashMap<String, OverlayFile>,
    pub online_files: HashMap<String, OverlayFile>,
}

enum Assets {
    Local(LocalAssets),
    Remote(HashMap<String, String>),
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RuntimeDescriptor {
    version: u32,
    asset_base: String,
    game: Map<String, Value>,
    manifest: Manifest,
}

pub struct Config {
    pub dist: PathBuf,
    pub module_hash: String,
    pub game_json: Vec<u8>,
    pub asset_base: Option<String>,
    assets: Assets,
    manifest: Mutex<Option<Manifest>>,
}

impl Config {
    pub fn load(
        dist: PathBuf,
        wasm: PathBuf,
        metadata: PathBuf,
        data: PathBuf,
        hd_fonts: Option<PathBuf>,
        online_data: Option<PathBuf>,
        asset_base: Option<String>,
        strict_data: bool,
    ) -> Result<Self, String> {
        let errors = validate(&dist, &wasm, &metadata, &data, strict_data);
        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }
        let asset_base = asset_base.map(validate_asset_base).transpose()?;
        let module_hash = hash_file(&wasm).map_err(|e| e.to_string())?;
        let module_stamp = FileStamp::from_meta(&fs::metadata(&wasm).map_err(|e| e.to_string())?);
        let mut game_info: Map<String, Value> =
            serde_json::from_str(&fs::read_to_string(&metadata).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let mut font_files = HashMap::new();
        if let Some(dir) = hd_fonts {
            if game_info.get("hdFonts").and_then(|v| v.as_i64()) != Some(1) {
                return Err(
                    "rebuild Wasm with HD font scaling support before enabling fonts".into(),
                );
            }
            font_files = load_fonts(&dir, &data)?;
        }
        let online_files = match online_data {
            Some(dir) => load_overlay(
                &dir,
                &data,
                "nfsu1-online-data",
                &["global/globalb.lzc"],
                false,
            )?,
            None => HashMap::new(),
        };
        let short = &module_hash[..12.min(module_hash.len())];
        game_info.insert("rev".into(), Value::String(format!("nfsu1-local-{short}")));
        game_info.insert("module".into(), Value::String(module_hash.clone()));
        game_info.remove("moduleUrl");
        if let Some(base) = &asset_base {
            game_info.insert(
                "moduleUrl".into(),
                Value::String(format!("{base}game.wasm")),
            );
            game_info.insert("rev".into(), Value::String(remote_rev(&module_hash, base)));
        }
        let game_json = serde_json::to_vec(&Value::Object(game_info)).map_err(|e| e.to_string())?;
        Ok(Self {
            dist: dist.canonicalize().map_err(|e| e.to_string())?,
            module_hash,
            game_json,
            asset_base,
            assets: Assets::Local(LocalAssets {
                wasm: wasm.canonicalize().map_err(|e| e.to_string())?,
                data: data.canonicalize().map_err(|e| e.to_string())?,
                module_stamp,
                font_files,
                online_files,
            }),
            manifest: Mutex::new(None),
        })
    }

    pub fn load_remote(dist: PathBuf, descriptor: &Path) -> Result<Self, String> {
        if !dist.join("index.html").is_file() || !dist.join("main.js").is_file() {
            return Err(format!(
                "dist must contain index.html and main.js: {}",
                dist.display()
            ));
        }
        let runtime: RuntimeDescriptor =
            serde_json::from_reader(fs::File::open(descriptor).map_err(|e| e.to_string())?)
                .map_err(|e| format!("invalid remote runtime: {e}"))?;
        let files = runtime.validate()?;
        Ok(Self {
            dist: dist.canonicalize().map_err(|e| e.to_string())?,
            module_hash: runtime.game["module"].as_str().unwrap().to_owned(),
            game_json: serde_json::to_vec(&runtime.game).map_err(|e| e.to_string())?,
            asset_base: Some(runtime.asset_base),
            assets: Assets::Remote(files),
            manifest: Mutex::new(Some(runtime.manifest)),
        })
    }

    pub fn export_runtime(&self, destination: &Path) -> Result<(), String> {
        let runtime = RuntimeDescriptor {
            version: 1,
            asset_base: self
                .asset_base
                .clone()
                .ok_or("--export-runtime requires --asset-base")?,
            game: serde_json::from_slice(&self.game_json).map_err(|e| e.to_string())?,
            manifest: self.get_manifest().map_err(|e| e.message.to_owned())?,
        };
        runtime.validate()?;
        fs::write(
            destination,
            serde_json::to_vec_pretty(&runtime).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
    }

    pub fn local_assets(&self) -> Option<&LocalAssets> {
        match &self.assets {
            Assets::Local(local) => Some(local),
            Assets::Remote(_) => None,
        }
    }

    pub fn remote_data_url(&self, parts: &[String]) -> Result<String, RequestError> {
        let Assets::Remote(files) = &self.assets else {
            return Err(RequestError::new(StatusCode::NOT_FOUND, "not found"));
        };
        let path = files
            .get(&parts.join("/").to_lowercase())
            .ok_or_else(|| RequestError::new(StatusCode::NOT_FOUND, "not found"))?;
        let encoded = path
            .split('/')
            .map(|part| {
                const ENCODE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
                    .remove(b'-')
                    .remove(b'.')
                    .remove(b'_')
                    .remove(b'~');
                percent_encoding::utf8_percent_encode(part, ENCODE).to_string()
            })
            .collect::<Vec<_>>()
            .join("/");
        Ok(format!(
            "{}data/{encoded}",
            self.asset_base.as_ref().unwrap()
        ))
    }

    pub fn get_manifest(&self) -> Result<Manifest, RequestError> {
        let mut guard = self
            .manifest
            .lock()
            .map_err(|_| RequestError::new(StatusCode::INTERNAL_SERVER_ERROR, "lock poisoned"))?;
        if guard.is_none() {
            let local = self.local_assets().ok_or_else(|| {
                RequestError::new(StatusCode::INTERNAL_SERVER_ERROR, "manifest missing")
            })?;
            let mut manifest = build_manifest(&local.data).map_err(|_| {
                RequestError::new(StatusCode::INTERNAL_SERVER_ERROR, "manifest failed")
            })?;
            manifest.data_base = self.asset_base.as_ref().map(|base| format!("{base}data/"));
            for entry in &mut manifest.files {
                let key = entry.p.to_ascii_lowercase();
                if let Some(file) = local
                    .font_files
                    .get(&key)
                    .or_else(|| local.online_files.get(&key))
                {
                    entry.s = Some(file.stamp.size);
                    entry.m = Some(file.mtime);
                }
            }
            *guard = Some(manifest);
        }
        Ok(guard.as_ref().unwrap().clone())
    }

    pub fn wasm_stamp_matches(&self) -> bool {
        let Some(local) = self.local_assets() else {
            return false;
        };
        fs::metadata(&local.wasm)
            .ok()
            .map(|m| FileStamp::from_meta(&m) == local.module_stamp)
            .unwrap_or(false)
    }
}

fn remote_rev(module_hash: &str, base: &str) -> String {
    let release = hex::encode(Sha256::digest(base.as_bytes()));
    format!("nfsu1-{}-{}", &module_hash[..12], &release[..12])
}

impl RuntimeDescriptor {
    fn validate(&self) -> Result<HashMap<String, String>, String> {
        if self.version != 1 {
            return Err("unsupported remote runtime version".into());
        }
        if validate_asset_base(self.asset_base.clone())? != self.asset_base {
            return Err("remote assetBase must have a trailing slash".into());
        }
        let hash = self
            .game
            .get("module")
            .and_then(Value::as_str)
            .filter(|hash| {
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or("invalid remote module hash")?;
        for key in ["pages", "maxPages", "guestEnd", "size"] {
            if self
                .game
                .get(key)
                .and_then(Value::as_u64)
                .is_none_or(|n| n == 0 || n > 9_007_199_254_740_991)
            {
                return Err(format!("invalid remote metadata {key}"));
            }
        }
        let pages = self.game["pages"].as_u64().unwrap();
        let max_pages = self.game["maxPages"].as_u64().unwrap();
        if pages > max_pages
            || max_pages > 65536
            || self.game["guestEnd"].as_u64().unwrap() > pages * 65536
        {
            return Err("invalid remote memory limits".into());
        }
        if self
            .game
            .get("hdFonts")
            .is_some_and(|value| value.as_u64().is_none_or(|n| n > 1))
            || ["opt", "lift"]
                .iter()
                .any(|key| self.game.get(*key).is_some_and(|value| !value.is_string()))
        {
            return Err("invalid remote optional module metadata".into());
        }
        if self.game.get("moduleUrl").and_then(Value::as_str)
            != Some(format!("{}game.wasm", self.asset_base).as_str())
            || self.game.get("rev").and_then(Value::as_str)
                != Some(remote_rev(hash, &self.asset_base).as_str())
        {
            return Err("remote module URL or revision does not match assetBase/module".into());
        }
        if self.manifest.data_base.as_deref() != Some(format!("{}data/", self.asset_base).as_str())
        {
            return Err("remote manifest dataBase does not match assetBase".into());
        }
        let mut entries = HashMap::new();
        let mut files = HashMap::new();
        for entry in &self.manifest.files {
            let parts = entry.p.split('/').collect::<Vec<_>>();
            if parts.iter().any(|p| {
                p.is_empty()
                    || *p == "."
                    || *p == ".."
                    || p.contains('\\')
                    || p.chars().any(char::is_control)
            }) {
                return Err(format!("invalid remote manifest path: {}", entry.p));
            }
            let is_dir = entry.d == Some(true);
            if (is_dir && (entry.s.is_some() || entry.m.is_some()))
                || (!is_dir
                    && (entry.d.is_some()
                        || entry.s.is_none_or(|s| s > 9_007_199_254_740_991)
                        || entry
                            .m
                            .is_none_or(|m| !(0..=9_007_199_254_740_991).contains(&m))))
            {
                return Err(format!("invalid remote manifest entry: {}", entry.p));
            }
            let key = entry.p.to_lowercase();
            if entries
                .insert(key.clone(), (entry.p.as_str(), is_dir))
                .is_some()
            {
                return Err(format!("duplicate remote manifest path: {}", entry.p));
            }
            if !is_dir {
                files.insert(key, entry.p.clone());
            }
        }
        for entry in &self.manifest.files {
            let mut path = entry.p.as_str();
            while let Some((parent, _)) = path.rsplit_once('/') {
                if entries.get(&parent.to_lowercase()) != Some(&(parent, true)) {
                    return Err(format!("missing remote manifest directory: {parent}"));
                }
                path = parent;
            }
        }
        Ok(files)
    }
}

fn validate_asset_base(base: String) -> Result<String, String> {
    let invalid = || {
        "--asset-base must be an HTTPS release URL without credentials, query or fragment"
            .to_string()
    };
    let uri: axum::http::Uri = base.parse().map_err(|_| invalid())?;
    let authority = uri.authority().ok_or_else(invalid)?;
    if uri.scheme_str() != Some("https")
        || authority.as_str().contains('@')
        || uri.host().is_none_or(str::is_empty)
        || uri.query().is_some()
        || base.contains('#')
        || base.contains('\\')
        || decoded_parts(uri.path()).is_err()
    {
        return Err(invalid());
    }
    Ok(format!("{}/", base.trim_end_matches('/')))
}

fn load_fonts(directory: &Path, data: &Path) -> Result<HashMap<String, OverlayFile>, String> {
    load_overlay(
        directory,
        data,
        "nfsu1-hd-fonts",
        &["global/globala.bun", "languages/languagetextures.bin"],
        true,
    )
}

fn load_overlay(
    directory: &Path,
    data: &Path,
    kind: &str,
    allowed: &[&str],
    require_all: bool,
) -> Result<HashMap<String, OverlayFile>, String> {
    let report: Value = serde_json::from_str(
        &fs::read_to_string(directory.join("manifest.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if report.get("kind").and_then(|v| v.as_str()) != Some(kind) {
        return Err(format!("expected a prepared {kind} manifest"));
    }
    let entries = report
        .get("files")
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("{kind} manifest missing files"))?;
    let paths: Vec<String> = entries
        .iter()
        .filter_map(|e| {
            e.get("path")
                .and_then(|p| p.as_str())
                .map(|s| s.to_ascii_lowercase())
        })
        .collect();
    if paths.len() != entries.len()
        || (require_all && entries.len() != allowed.len())
        || paths.iter().any(|p| !allowed.contains(&p.as_str()))
        || paths
            .iter()
            .enumerate()
            .any(|(i, p)| paths[..i].contains(p))
    {
        return Err(format!("{kind} manifest has invalid replacement paths"));
    }
    let mut out = HashMap::new();
    for entry in entries {
        let path_str = entry
            .get("path")
            .and_then(|p| p.as_str())
            .ok_or_else(|| "overlay entry missing path".to_string())?;
        let parts = decoded_parts(&format!("/{path_str}")).map_err(|e| e.message.to_string())?;
        let original = resolve_under(data, &parts).map_err(|e| e.message.to_string())?;
        let replacement =
            resolve_under(&directory.join("data"), &parts).map_err(|e| e.message.to_string())?;
        let source_sha = entry
            .get("source_sha256")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "overlay entry missing source_sha256".to_string())?;
        let sha = entry
            .get("sha256")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "overlay entry missing sha256".to_string())?;
        if hash_file(&original).map_err(|e| e.to_string())? != source_sha {
            return Err(format!(
                "{kind} source does not match: {path_str}; rebuild the overlay"
            ));
        }
        let digest = hash_file(&replacement).map_err(|e| e.to_string())?;
        if digest != sha {
            return Err(format!("{kind} output hash mismatch: {path_str}"));
        }
        let stamp = FileStamp::from_meta(&fs::metadata(&replacement).map_err(|e| e.to_string())?);
        let mtime = 0x0001_0000_0000_i64 + i64::from_str_radix(&digest[..8], 16).unwrap_or(0);
        out.insert(
            path_str.to_ascii_lowercase(),
            OverlayFile {
                path: replacement,
                stamp,
                mtime,
            },
        );
    }
    Ok(out)
}

pub fn validate(
    dist: &Path,
    wasm: &Path,
    metadata: &Path,
    data: &Path,
    strict_data: bool,
) -> Vec<String> {
    let mut errors = Vec::new();
    for (label, path) in [
        ("dist", dist),
        ("wasm", wasm),
        ("metadata", metadata),
        ("data", data),
    ] {
        if !path.exists() {
            errors.push(format!("{label} path does not exist: {}", path.display()));
        }
    }
    if dist.exists()
        && (!dist.is_dir() || !dist.join("index.html").is_file() || !dist.join("main.js").is_file())
    {
        errors.push(format!(
            "dist must contain index.html and main.js: {}",
            dist.display()
        ));
    }
    if wasm.exists() && !wasm.is_file() {
        errors.push(format!("wasm is not a file: {}", wasm.display()));
    }
    if metadata.exists() {
        match fs::read_to_string(metadata)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        {
            Some(Value::Object(info)) => {
                for key in ["pages", "maxPages", "guestEnd", "size"] {
                    let ok = info.get(key).and_then(|v| v.as_u64()).is_some();
                    if !ok {
                        errors.push(format!("invalid metadata {key}"));
                    }
                }
                if let (Some(size), Ok(meta)) = (
                    info.get("size").and_then(|v| v.as_u64()),
                    fs::metadata(wasm),
                ) {
                    if wasm.is_file() && size != meta.len() {
                        errors.push(format!("size is {size}, but wasm is {} bytes", meta.len()));
                    }
                }
            }
            _ => errors.push(format!("invalid metadata {}", metadata.display())),
        }
    }
    if data.exists() && !data.is_dir() {
        errors.push(format!("data is not a directory: {}", data.display()));
    }
    if strict_data && data.exists() && data.is_dir() {
        if let Ok(walker) = walkdir_symlinks(data) {
            for path in walker {
                errors.push(format!(
                    "unexpected symlink in private data: {}",
                    path.display()
                ));
            }
        }
    }
    errors
}

fn walkdir_symlinks(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_symlink() {
                out.push(path);
            } else if path.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(out)
}

pub fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use axum::extract::State;
    use axum::http::{header, HeaderMap, Method, Uri};
    use serde_json::json;

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "nfsu1-runtime-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir_all(root.join("dist")).unwrap();
            fs::create_dir_all(root.join("data/Empty/Nested")).unwrap();
            fs::write(root.join("dist/index.html"), "<html></html>").unwrap();
            fs::write(root.join("dist/main.js"), "").unwrap();
            fs::write(root.join("game.wasm"), b"test module").unwrap();
            fs::write(
                root.join("game.json"),
                serde_json::to_vec(&json!({
                    "pages":1, "maxPages":2, "guestEnd":65536, "size":11, "hdFonts":1,
                }))
                .unwrap(),
            )
            .unwrap();
            for (directory, kind, paths) in [
                (
                    "fonts",
                    "nfsu1-hd-fonts",
                    vec!["Global/GLOBALA.BUN", "Languages/LanguageTextures.bin"],
                ),
                ("online", "nfsu1-online-data", vec!["Global/GlobalB.lzc"]),
            ] {
                let mut entries = Vec::new();
                for path in paths {
                    let original = root.join("data").join(path);
                    let replacement = root.join(directory).join("data").join(path);
                    fs::create_dir_all(original.parent().unwrap()).unwrap();
                    fs::create_dir_all(replacement.parent().unwrap()).unwrap();
                    fs::write(&original, b"original").unwrap();
                    fs::write(&replacement, format!("replacement {path}")).unwrap();
                    entries.push(json!({"path":path, "source_sha256":hash_file(&original).unwrap(), "sha256":hash_file(&replacement).unwrap()}));
                }
                fs::write(
                    root.join(directory).join("manifest.json"),
                    serde_json::to_vec(&json!({"kind":kind,"files":entries})).unwrap(),
                )
                .unwrap();
            }
            fs::create_dir_all(root.join("data/Weird #?")).unwrap();
            fs::write(root.join("data/Weird #?/sp ace%é.bin"), b"special").unwrap();
            Self { root }
        }

        fn local(&self) -> Config {
            Config::load(
                self.root.join("dist"),
                self.root.join("game.wasm"),
                self.root.join("game.json"),
                self.root.join("data"),
                Some(self.root.join("fonts")),
                Some(self.root.join("online")),
                Some("https://assets.example/releases/release-1/".into()),
                true,
            )
            .unwrap()
        }

        fn descriptor(&self) -> PathBuf {
            let descriptor = self.root.join("runtime.json");
            self.local().export_runtime(&descriptor).unwrap();
            descriptor
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[tokio::test]
    async fn exported_runtime_preserves_overlays_and_works_without_local_assets() {
        let fixture = Fixture::new();
        let local = fixture.local();
        let manifest = local.get_manifest().unwrap();
        assert!(manifest
            .files
            .iter()
            .any(|e| e.p == "Empty/Nested" && e.d == Some(true)));
        let font = manifest
            .files
            .iter()
            .find(|e| e.p == "Global/GLOBALA.BUN")
            .unwrap();
        let digest = hash_file(&fixture.root.join("fonts/data/Global/GLOBALA.BUN")).unwrap();
        assert_eq!(
            font.m,
            Some(0x0001_0000_0000_i64 + i64::from_str_radix(&digest[..8], 16).unwrap())
        );
        assert_eq!(
            font.s,
            Some(
                fs::metadata(fixture.root.join("fonts/data/Global/GLOBALA.BUN"))
                    .unwrap()
                    .len()
            )
        );
        let descriptor = fixture.descriptor();
        for directory in ["data", "fonts", "online"] {
            fs::remove_dir_all(fixture.root.join(directory)).unwrap();
        }
        fs::remove_file(fixture.root.join("game.wasm")).unwrap();
        fs::remove_file(fixture.root.join("game.json")).unwrap();
        let remote = Config::load_remote(fixture.root.join("dist"), &descriptor).unwrap();
        assert!(remote.local_assets().is_none());
        assert_eq!(remote.game_json, local.game_json);
        assert_eq!(remote.get_manifest().unwrap(), manifest);
        let hash = remote.module_hash.clone();
        let state = crate::handlers::AppState {
            config: Arc::new(remote),
            lan: crate::lan::LanSwitch::new(4),
            store: Arc::new(crate::store::Store::open(std::path::Path::new(":memory:")).unwrap()),
            admin_token: Arc::new(None),
        };
        for (method, path, status, location) in [
            (Method::GET, format!("/game.wasm?v={hash}"), StatusCode::TEMPORARY_REDIRECT, Some("https://assets.example/releases/release-1/game.wasm")),
            (Method::GET, "/game.wasm?v=stale".into(), StatusCode::CONFLICT, None),
            (Method::HEAD, "/data/global/globala.bun".into(), StatusCode::TEMPORARY_REDIRECT, Some("https://assets.example/releases/release-1/data/Global/GLOBALA.BUN")),
            (Method::GET, "/data/Weird%20%23%3F/sp%20ace%25%C3%A9.bin".into(), StatusCode::TEMPORARY_REDIRECT, Some("https://assets.example/releases/release-1/data/Weird%20%23%3F/sp%20ace%25%C3%A9.bin")),
            (Method::GET, "/data/Empty".into(), StatusCode::NOT_FOUND, None),
            (Method::GET, "/data/missing.bin".into(), StatusCode::NOT_FOUND, None),
            (Method::GET, "/data/%2e%2e/private".into(), StatusCode::BAD_REQUEST, None),
        ] {
            let response = crate::handlers::handle(State(state.clone()), method, path.parse::<Uri>().unwrap(), HeaderMap::new()).await;
            assert_eq!(response.status(), status, "{path}");
            assert_eq!(response.headers().get(header::LOCATION).map(|h| h.to_str().unwrap()), location, "{path}");
            assert_eq!(response.headers()["cross-origin-embedder-policy"], "require-corp");
        }
    }

    #[test]
    fn remote_runtime_rejects_inconsistent_metadata_and_unsafe_manifests() {
        let fixture = Fixture::new();
        let descriptor = fixture.descriptor();
        let valid: Value = serde_json::from_slice(&fs::read(&descriptor).unwrap()).unwrap();
        let mut mutations = Vec::new();
        for (field, value) in [
            ("module", json!("bad-hash")),
            ("size", json!(0)),
            ("size", json!("11")),
            ("pages", json!(3)),
            ("guestEnd", json!(65537)),
            ("hdFonts", json!("1")),
            ("rev", json!("stale")),
            ("moduleUrl", json!("https://other.example/game.wasm")),
        ] {
            let mut changed = valid.clone();
            changed["game"][field] = value;
            mutations.push(changed);
        }
        for (field, value) in [
            ("version", json!(2)),
            (
                "assetBase",
                json!("http://assets.example/releases/release-1/"),
            ),
            (
                "assetBase",
                json!("https://user:pass@assets.example/releases/release-1/"),
            ),
            (
                "assetBase",
                json!("https://assets.example/releases/release-1/?secret=1"),
            ),
        ] {
            let mut changed = valid.clone();
            changed[field] = value;
            mutations.push(changed);
        }
        let mut changed = valid.clone();
        changed["manifest"]["dataBase"] = json!("https://other.example/data/");
        mutations.push(changed);
        for entry in [
            json!({"p":"../private","s":1,"m":0}),
            json!({"p":"/absolute","s":1,"m":0}),
            json!({"p":"a\\b","s":1,"m":0}),
            json!({"p":"a//b","s":1,"m":0}),
            json!({"p":"file","s":1,"m":-1}),
            json!({"p":"file","s":"1","m":0}),
            json!({"p":"file","d":false,"s":1,"m":0}),
            json!({"p":"directory","d":true,"s":1}),
            json!({"p":"missing/parent","s":1,"m":0}),
        ] {
            let mut changed = valid.clone();
            changed["manifest"]["files"]
                .as_array_mut()
                .unwrap()
                .push(entry);
            mutations.push(changed);
        }
        let mut changed = valid.clone();
        changed["manifest"]["files"]
            .as_array_mut()
            .unwrap()
            .push(json!({"p":"GLOBAL/globala.bun","s":1,"m":0}));
        mutations.push(changed);
        let mut changed = valid.clone();
        changed["manifest"]["files"]
            .as_array_mut()
            .unwrap()
            .push(json!({"p":"Weird #?/sp ace%É.bin","s":1,"m":0}));
        mutations.push(changed);
        for (index, changed) in mutations.iter().enumerate() {
            fs::write(&descriptor, serde_json::to_vec(changed).unwrap()).unwrap();
            assert!(
                Config::load_remote(fixture.root.join("dist"), &descriptor).is_err(),
                "mutation {index} was accepted"
            );
        }
    }
}

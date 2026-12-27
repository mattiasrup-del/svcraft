//! The jar plus resource packs (zip or folder) seen as one tree; later layers win. Never writes.
//! Vanilla pack rules: `overlays` and `filter` of pack.mcmeta, and a .mcmeta file only counts for a file
//! from the same or a lower layer.
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

type Zip = zip::ZipArchive<Cursor<Arc<[u8]>>>;

/// Resource pack format of 1.21.11 (version.json in the jar: 75.0).
const FORMAT: (u64, u64) = (75, 0);

#[derive(Clone)]
struct Entry { layer: usize, zip: usize, file: Option<PathBuf> }

pub struct Sources {
    zips: Vec<Option<Zip>>,
    /// path inside the tree -> providers, lowest first
    index: HashMap<String, Vec<Entry>>,
}

/// A format bound: 75, [75, 0] or nothing. `top` fills an omitted minor version.
fn version(v: Option<&Value>, top: u64) -> Option<(u64, u64)> {
    match v? {
        Value::Array(a) => Some((a.first()?.as_u64()?, a.get(1).and_then(|m| m.as_u64()).unwrap_or(top))),
        v => Some((v.as_u64()?, top)),
    }
}

/// Does an overlay entry apply to this game version?
fn applies(e: &Value) -> bool {
    let (min, max) = (version(e.get("min_format"), 0), version(e.get("max_format"), u64::MAX));
    if let (Some(a), Some(b)) = (min, max) { return a <= FORMAT && FORMAT <= b; }
    let (a, b) = match e.get("formats") {
        Some(Value::Array(a)) => (a.first().and_then(|v| v.as_u64()), a.get(1).and_then(|v| v.as_u64())),
        Some(Value::Object(o)) => (o.get("min_inclusive").and_then(|v| v.as_u64()), o.get("max_inclusive").and_then(|v| v.as_u64())),
        Some(v) => (v.as_u64(), v.as_u64()),
        None => return false,
    };
    a.is_some_and(|a| a <= FORMAT.0) && b.is_some_and(|b| FORMAT.0 <= b)
}

fn wanted(p: &str) -> bool {
    if p.starts_with("data/minecraft/worldgen/biome/") { return true; }
    let Some(rest) = p.strip_prefix("assets/") else { return false };
    let Some((_, rest)) = rest.split_once('/') else { return false };
    rest.starts_with("blockstates/") || rest.starts_with("models/") || rest.starts_with("textures/")
        || rest.starts_with("optifine/") || rest.starts_with("atlases/") || rest.starts_with("shaders/") || rest.starts_with("sounds") || rest.starts_with("lang/")
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() { walk(root, &p, out)?; }
        else if let Ok(r) = p.strip_prefix(root) {
            out.push((r.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"), p.clone()));
        }
    }
    Ok(())
}

impl Sources {
    pub fn open(jar: &Path, packs: &[PathBuf]) -> crate::Result<Sources> {
        let mut s = Sources { zips: Vec::new(), index: HashMap::new() };
        for (layer, path) in std::iter::once(jar).chain(packs.iter().map(|p| p.as_path())).enumerate() {
            let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
            // every file of this pack by its name inside the pack
            let mut files: HashMap<String, Entry> = HashMap::new();
            let mut meta = None;
            if path.is_dir() {
                let mut list = Vec::new();
                walk(path, path, &mut list).map_err(|e| fail(&e))?;
                for (name, file) in list { files.insert(name, Entry { layer, zip: usize::MAX, file: Some(file) }); }
                meta = std::fs::read(path.join("pack.mcmeta")).ok();
                s.zips.push(None);
            } else {
                let bytes: Arc<[u8]> = std::fs::read(path).map_err(|e| fail(&e))?.into();
                let mut z = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| fail(&e))?;
                for i in 0..z.len() {
                    if let Some(n) = z.name_for_index(i) {
                        if !n.ends_with('/') { files.insert(n.to_string(), Entry { layer, zip: i, file: None }); }
                    }
                }
                if let Ok(mut f) = z.by_name("pack.mcmeta") {
                    let mut v = Vec::new();
                    if f.read_to_end(&mut v).is_ok() { meta = Some(v); }
                }
                s.zips.push(Some(z));
            }
            let meta: Value = if layer == 0 { Value::Null } else {
                meta.and_then(|m| serde_json::from_slice(m.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&m)).ok()).unwrap_or(Value::Null)
            };
            // filter: hide matching files of the layers below
            for f in meta.pointer("/filter/block").and_then(|v| v.as_array()).into_iter().flatten() {
                let pattern = |k: &str| match f.get(k).and_then(|v| v.as_str()) { Some(p) => regex::Regex::new(p).ok().map(Some), None => Some(None) };
                let (Some(ns), Some(file)) = (pattern("namespace"), pattern("path")) else { continue };
                s.index.retain(|name, _| {
                    let Some((n, p)) = name.strip_prefix("assets/").and_then(|r| r.split_once('/')) else { return true };
                    !(ns.as_ref().is_none_or(|r| r.is_match(n)) && file.as_ref().is_none_or(|r| r.is_match(p)))
                });
            }
            // the base tree, then each matching overlay directory over it, in the listed order
            let mut tree: HashMap<&str, &Entry> = files.iter().filter(|(n, _)| n.starts_with("assets/") || (layer == 0 && n.starts_with("data/"))).map(|(n, e)| (n.as_str(), e)).collect();
            for o in meta.pointer("/overlays/entries").and_then(|v| v.as_array()).into_iter().flatten() {
                let Some(dir) = o.get("directory").and_then(|d| d.as_str()) else { continue };
                if !applies(o) { continue; }
                let prefix = format!("{dir}/");
                for (n, e) in &files {
                    if let Some(rest) = n.strip_prefix(&prefix) { if rest.starts_with("assets/") { tree.insert(rest, e); } }
                }
            }
            for (name, e) in tree {
                if wanted(name) { s.index.entry(name.to_string()).or_default().push(e.clone()); }
            }
        }
        Ok(s)
    }
    /// A cheap per-thread handle (the archive bytes and directory are shared).
    pub fn reader(&self) -> Reader<'_> { Reader { src: self, zips: self.zips.clone() } }
    pub fn names(&self) -> impl Iterator<Item = &str> { self.index.keys().map(|s| s.as_str()) }
    /// Which layer the winning file comes from: 0 = the jar, n = the n-th pack.
    pub fn layer(&self, path: &str) -> Option<usize> { self.index.get(path)?.last().map(|e| e.layer) }
}

#[derive(Clone)]
pub struct Reader<'a> { src: &'a Sources, zips: Vec<Option<Zip>> }
impl Reader<'_> {
    fn read(&mut self, e: &Entry) -> Option<Vec<u8>> {
        if let Some(f) = &e.file { return std::fs::read(f).ok(); }
        let mut f = self.zips[e.layer].as_mut()?.by_index(e.zip).ok()?;
        let mut v = Vec::with_capacity(f.size() as usize);
        f.read_to_end(&mut v).ok()?;
        Some(v)
    }
    pub fn layer(&self, path: &str) -> Option<usize> { self.src.layer(path) }
    pub fn get(&mut self, path: &str) -> Option<Vec<u8>> {
        let e = self.src.index.get(path)?.last()?;
        self.read(e)
    }
    /// The file from every layer that has it, lowest first (the game merges blockstate files this way).
    pub fn json_stack(&mut self, path: &str) -> Vec<serde_json::Value> {
        let src = self.src;
        src.index.get(path).into_iter().flatten().filter_map(|e| serde_json::from_slice(&self.read(e)?).ok()).collect()
    }
    pub fn json(&mut self, path: &str) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.get(path)?).ok()
    }
}

/// "block/stone" or "minecraft:block/stone" -> "minecraft:block/stone"
pub fn full_id(s: &str) -> String {
    if s.contains(':') { s.to_string() } else { format!("minecraft:{s}") }
}
/// "minecraft:block/stone" + ("textures", ".png") -> "assets/minecraft/textures/block/stone.png"
pub fn asset_path(id: &str, kind: &str, ext: &str) -> String {
    let (ns, p) = id.split_once(':').unwrap_or(("minecraft", id));
    format!("assets/{ns}/{kind}/{p}{ext}")
}

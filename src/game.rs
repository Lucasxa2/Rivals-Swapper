//! Read-only access to the game's containers: IoStore (.utoc/.ucas) through
//! retoc and classic .pak through repak. Opened once per session.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail};
use retoc::container_header::{EIoContainerHeaderVersion, StoreEntry};
use retoc::iostore::{self, ChunkInfo, IoStoreTrait, PackageInfo};
use retoc::ser::ReadExt;
use retoc::{
    AesKey, Config, EIoChunkType, EIoStoreTocVersion, FGuid, FIoChunkId, FIoChunkIdRaw, FPackageId,
};

pub const AES_KEY: &str = "0x0C263D8C22DCB085894899C3A3796383E9BF9DE0CBFB08C9BF2DEF2E84F29D74";
/// Containers keyed with a non-default encryption key GUID: (guid as stored in the .utoc, key).
const EXTRA_AES_KEYS: &[(&str, &str)] = &[(
    "b53e535f8feeea44aacc46c9d5a1e707",
    "0xc1149b1dbecf933c290c328a764427c1ca2aec6d9efebd6a7750ee3fab0a059e",
)];

pub struct Game {
    paks_dir: PathBuf,
    store: Store,
    skins: OnceLock<SkinIndex>,
    /// How many RS_OVERLAY containers sit at the front of the store.
    overlay: usize,
}

/// What the game files hold per skin id.
#[derive(Default)]
pub struct SkinIndex {
    /// Skeletal meshes as (form, package). Single-form heroes have one at
    /// Meshes/SK_{hero}_{skin} (a few skins use Mesh/); multi-form heroes (Hulk, Cloak & Dagger, ...) have
    /// one per form folder: Meshes/10111/SK_10111_1011001 is form 1.
    pub meshes: HashMap<String, Vec<(u8, String)>>,
    /// Skins with a {skin}_ChildBP (retextures have one but no mesh).
    pub blueprints: HashSet<String>,
    /// Lobby (menu) meshes, same layout as `meshes`: SK_{hero}_{skin}_Lobby.
    pub lobby: HashMap<String, Vec<(u8, String)>>,
    /// Lobby material instances per skin: slot suffix -> package
    /// (Materials/[form/]Lobby/MI_{skin}_{slot}). Recolors ship these without a lobby mesh.
    pub lobby_materials: HashMap<String, HashMap<String, String>>,
    /// Sound tables per skin: kind ("SoundTable", "GAS_SoundTable") -> package
    /// ({skin}_{kind}). Data tables of ability sound events; legendary skins
    /// point some abilities at their own events.
    pub sound_tables: HashMap<String, HashMap<String, String>>,
    /// Gameplay cue blueprints per skin: path under Cues/ -> package. A skin's
    /// cue at the same relative path as a default skin's cue is that ability's VFX.
    pub cues: HashMap<String, HashMap<String, String>>,
    /// Skins with particle systems of their own (VFX/Particles/Characters/{hero}/{skin}/).
    pub vfx: HashSet<String>,
    /// Peni's pilot meshes per skin: 1042_Girl/Meshes/SK_1042_Girl_{skin} -> package.
    pub girl: HashMap<String, String>,
    /// Weapon meshes per skin: (key, package). The key is "<weapon folder>/<file>" lowercased
    /// with the skin id replaced by "{id}", so the same weapon matches across skins
    /// (e.g. "launcher_l/sk_wp_{id}_launcher_l").
    pub cannons: HashMap<String, Vec<(String, String)>>,
    /// Weapon material instances per skin: slot suffix -> package (outside Lobby folders).
    pub weapon_mats: HashMap<String, HashMap<String, String>>,
    /// Same, for materials in Lobby folders.
    pub weapon_mats_lobby: HashMap<String, HashMap<String, String>>,
    /// Materials in first-person weapon folders (".../Weapons/<dir>_1P/..."), which reuse the
    /// third-person MI names: lowercased package -> package.
    pub weapon_mats_1p: HashMap<String, HashMap<String, String>>,
    /// Every weapon mesh per skin as (letters of its name without the id, package), including the
    /// default skin's meshes named after the ability instead of the skin id (Rocket's
    /// SK_Device_Up_102341): lets `cannons` pair a skin's SK_1023002_Device_Up with them.
    pub weapon_names: HashMap<String, Vec<(String, String)>>,
}

/// "SK_1023002_Device_Up" and "SK_Device_Up_102341" both give "deviceup": lowercase letters only,
/// without the SK_/SM_/WP_ prefix.
fn weapon_norm(file: &str) -> String {
    let mut s = file.to_ascii_lowercase();
    loop {
        let t = ["sk_", "sm_", "wp_"].iter().find_map(|p| s.strip_prefix(p).map(str::to_string));
        match t {
            Some(t) => s = t,
            None => break,
        }
    }
    s.chars().filter(|c| c.is_ascii_lowercase()).collect()
}

impl Game {
    pub fn open(paks_dir: &Path) -> Result<Self> {
        let mut config = Config::default();
        config.aes_keys.insert(FGuid::default(), AES_KEY.parse()?);
        for (guid, key) in EXTRA_AES_KEYS {
            let bytes = hex::decode(guid)?;
            config
                .aes_keys
                .insert(Cursor::new(bytes).de()?, key.parse::<AesKey>()?);
        }
        let config = Arc::new(config);

        let mut store = Store::default();
        for entry in std::fs::read_dir(paks_dir).context("reading Paks folder")? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("utoc") {
                // A container for an unreleased patch can be on disk with a key we don't
                // have yet; skip it instead of failing the whole directory.
                match iostore::open(&path, config.clone()) {
                    Ok(c) => store.containers.push(c),
                    Err(e) => eprintln!("[game] skipping {}: {e:#}", path.display()),
                }
            }
        }
        if store.containers.is_empty() {
            bail!("No readable game containers in {}", paks_dir.display());
        }
        store.containers.sort_by(|a, b| {
            container_priority(b.container_name()).cmp(&container_priority(a.container_name()))
        });
        // Extra containers that win over the game's (RS_OVERLAY: .utoc files, ';'-separated),
        // e.g. a mod installed on top of a skin: the swap then carries the mod's version of
        // the skin's packages instead of the original ones.
        let mut overlay = 0;
        if let Some(list) = std::env::var_os("RS_OVERLAY") {
            let mut front = 0;
            for path in std::env::split_paths(&list) {
                match iostore::open(&path, config.clone()) {
                    Ok(c) => {
                        store.containers.insert(front, c);
                        front += 1;
                    }
                    Err(e) => eprintln!("[game] overlay {}: {e:#}", path.display()),
                }
            }
            overlay = front;
        }
        Ok(Self {
            paks_dir: paks_dir.to_path_buf(),
            store,
            skins: OnceLock::new(),
            overlay,
        })
    }

    /// Whether an RS_OVERLAY mod container supplies this package (for the log).
    pub fn from_overlay(&self, package: &str) -> bool {
        let chunk = bundle_chunk(package_id(package));
        self.store.containers[..self.overlay]
            .iter()
            .any(|c| c.chunk_path(chunk).is_some())
    }

    pub fn overlay_count(&self) -> usize {
        self.overlay
    }

    /// Read a file from the classic .pak files, e.g. "Marvel/Content/Localization/Game/en/Game.locres".
    /// Patch paks are checked first; only the paks needed are opened.
    pub fn read_pak_file(&self, path: &str) -> Result<Vec<u8>> {
        let mut paks: Vec<PathBuf> = std::fs::read_dir(&self.paks_dir)?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "pak"))
            .collect();
        let name = |p: &PathBuf| {
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        };
        paks.sort_by_key(|p| {
            (
                !name(p).ends_with("_P.pak"),
                !name(p).contains("Locres"),
                name(p),
            )
        });
        let key = pak_key()?;
        for pak_path in paks {
            let mut f = BufReader::new(File::open(&pak_path)?);
            let Ok(pak) = quiet_stdout(|| repak::PakBuilder::new().key(key.clone()).reader(&mut f))
            else {
                continue;
            };
            let rel = path
                .strip_prefix(pak.mount_point().trim_start_matches("../../../"))
                .unwrap_or(path);
            if let Ok(data) = pak.get(rel, &mut f) {
                return Ok(data);
            }
        }
        bail!("{path} not found in any .pak")
    }

    /// Whether `target` in the packed mod at `utoc` imports exactly the script
    /// objects (engine and Python classes) the game's own `package` does. Some of
    /// NetEase's Python classes have hashes that can't be rebuilt from their names;
    /// a package packed with a wrong one crashes the game while loading.
    #[cfg(test)]
    pub fn script_imports_survive(&self, package: &str, utoc: &Path, target: &str) -> Result<bool> {
        let script_imports = |store: &dyn IoStoreTrait, package: &str| -> Result<Vec<u64>> {
            use retoc::script_objects::FPackageObjectIndexType;
            let id = package_id(package);
            let data = store.read(bundle_chunk(id))?;
            let header = retoc::zen::FZenPackageHeader::deserialize(
                &mut Cursor::new(&data),
                store.package_store_entry(id),
                store
                    .container_file_version()
                    .context("no container version")?,
                store
                    .container_header_version()
                    .context("no container header version")?,
                None,
            )?;
            let mut hashes: Vec<u64> = header
                .import_map
                .iter()
                .filter(|i| i.kind() == FPackageObjectIndexType::ScriptImport)
                .map(|i| i.to_raw())
                .collect();
            hashes.sort_unstable();
            Ok(hashes)
        };
        let packed = iostore::open(utoc, Arc::new(Config::default()))?;
        Ok(script_imports(&self.store, package)? == script_imports(packed.as_ref(), target)?)
    }

    /// Names of every game container (highest priority first) that holds this package.
    pub fn containers_with(&self, package: &str) -> Vec<String> {
        let mut id = bundle_chunk(package_id(package));
        if let Some(v) = self.store.container_file_version() {
            id = id.with_version(v);
        }
        self.store
            .containers
            .iter()
            .filter(|c| c.has_chunk_id(id))
            .map(|c| c.container_name().to_string())
            .collect()
    }

    /// Which of `packages` ("/Game/...") a packed mod container actually holds: a package
    /// counts when its export-bundle chunk can be read back from the container.
    pub fn packed_contains(utoc: &Path, packages: &[String]) -> Result<Vec<(String, bool)>> {
        let packed = iostore::open(utoc, Arc::new(Config::default()))?;
        Ok(packages
            .iter()
            .map(|p| {
                let ok = packed.read(bundle_chunk(package_id(p))).is_ok();
                (p.clone(), ok)
            })
            .collect())
    }

    /// The names a package refers to, straight from its zen header (name map
    /// plus imported package paths): no conversion to legacy format, no files
    /// written. Import object names aren't included (zen imports are hashes).
    pub fn header_names(&self, package: &str) -> Result<Vec<String>> {
        let id = package_id(package);
        let data = self.store.read(bundle_chunk(id))?;
        let (toc, hdr) = (
            self.store
                .container_file_version()
                .context("no container version")?,
            self.store
                .container_header_version()
                .context("no container header version")?,
        );
        let header = retoc::zen::FZenPackageHeader::deserialize(
            &mut Cursor::new(&data),
            self.store.package_store_entry(id),
            toc,
            hdr,
            None,
        )?;
        let mut names = header.name_map.copy_raw_names();
        names.extend(header.imported_package_names);
        Ok(names)
    }

    /// Every package whose path starts with `prefix` ("/Game/...").
    pub fn packages_under(&self, prefix: &str) -> Vec<String> {
        self.store
            .chunks()
            .filter(|c| c.id().get_chunk_type() == EIoChunkType::ExportBundleData)
            .filter_map(|c| c.path())
            .filter_map(|p| {
                let rel = p.split("Marvel/Content/").nth(1)?.strip_suffix(".uasset")?;
                Some(format!("/Game/{rel}"))
            })
            .filter(|p| p.starts_with(prefix))
            .collect()
    }

    pub fn skins(&self) -> &SkinIndex {
        self.skins.get_or_init(|| {
            let mesh_re = regex::Regex::new(r"Marvel/Content/(Marvel/Characters/(\d{4})/(\d{7})/Mesh(?:es)?/(?:(\d{4,5})/)?SK_\d{4,5}_(\d{7})(_Lobby)?)\.uasset$").unwrap();
            let sound_re = regex::Regex::new(r"Marvel/Content/(Marvel/Characters/\d{4}/(\d{7})/(\d{7})_((?:GAS_)?SoundTable))\.uasset$").unwrap();
            let vfx_re = regex::Regex::new(r"Marvel/Content/Marvel/VFX/Particles/Characters/\d{4}/(\d{7})/").unwrap();
            let cue_re = regex::Regex::new(r"Marvel/Content/(Marvel/Characters/\d{4}/(\d{7})/Cues?/(.+))\.uasset$").unwrap();
            let lobby_mi_re = regex::Regex::new(r"Marvel/Content/(Marvel/Characters/\d{4}/(\d{7})/Materials/(?:[^/]*/)?Lobby/(?:[^/]*/)?MI_(\d{7})_([^/]+))\.uasset$").unwrap();
            let bp_re = regex::Regex::new(r"/Characters/\d{4}/(\d{7})/(\d{7})_ChildBP\.uasset$").unwrap();
                        let girl_re = regex::Regex::new(r"Marvel/Content/(Marvel/Characters/(\d{4})/(\d{7})/\d{4}_Girl/Meshes/SK_\d{4}_Girl_(\d{7}))\.uasset$").unwrap();
            let weapon_re = regex::Regex::new(r"Marvel/Content/(Marvel/Characters/(\d{4})/(\d{7})/Weapons/(?:([^/]+)/)?Mesh(?:es|s)?/([^/]+))\.uasset$").unwrap();
let wmat_re = regex::Regex::new(r"Marvel/Content/(Marvel/Characters/(\d{4})/(\d{7})/Weapons/((?:[^/]+/)*?)MI_(?:[A-Za-z]+_)?(\d{7})_([^/]+))\.uasset$").unwrap();
            let mut index = SkinIndex::default();
let skip: Vec<String> = std::env::var("RS_SKIP_WEAPONS").unwrap_or_default()
    .to_ascii_lowercase().split(',').filter(|s| !s.is_empty()).map(str::to_string).collect();
            for c in self.store.chunks().filter(|c| c.id().get_chunk_type() == EIoChunkType::ExportBundleData) {
                let Some(path) = c.path() else { continue };
                if let Some(m) = bp_re.captures(&path) {
                    if m[1] == m[2] {
                        index.blueprints.insert(m[1].to_string());
                    }
                    continue;
                }
                if let Some(m) = sound_re.captures(&path) {
                    if m[2] == m[3] {
                        index.sound_tables.entry(m[2].to_string()).or_default().insert(m[4].to_string(), format!("/Game/{}", &m[1]));
                    }
                    continue;
                }
                if let Some(m) = vfx_re.captures(&path) {
                    index.vfx.insert(m[1].to_string());
                    continue;
                }
                if let Some(m) = cue_re.captures(&path) {
                    index.cues.entry(m[2].to_string()).or_default().insert(m[3].to_string(), format!("/Game/{}", &m[1]));
                    continue;
                }
                if let Some(m) = lobby_mi_re.captures(&path) {
                    if m[2] == m[3] {
                        index.lobby_materials.entry(m[2].to_string()).or_default().insert(m[4].to_string(), format!("/Game/{}", &m[1]));
                    }
                    continue;
                }
if let Some(m) = wmat_re.captures(&path) {
    let dirs = m[4].to_ascii_lowercase();
    if m[3] == m[5] && !["mvp", "emote", "hovertofull"].iter().any(|w| dirs.contains(*w)) {
        if dirs.contains("_1p/") {
            let pkg = format!("/Game/{}", &m[1]);
            index.weapon_mats_1p.entry(m[3].to_string()).or_default()
                .insert(pkg.to_ascii_lowercase(), pkg);
        }
        let map = if dirs.contains("lobby") { &mut index.weapon_mats_lobby } else { &mut index.weapon_mats };
        map.entry(m[3].to_string()).or_default()
            .entry(m[6].to_string())
            .or_insert_with(|| format!("/Game/{}", &m[1]));
    }
    continue;
}
              if let Some(m) = weapon_re.captures(&path) {
    let (hero, skin, file) = (&m[2], &m[3], &m[5]);
let dir = m.get(4).map_or("", |d| d.as_str());
    let lower = file.to_ascii_lowercase();
    let is_mesh = !(lower.ends_with("_skeleton") || lower.contains("physics"));
    if is_mesh && skin.starts_with(hero) {
        let d = dir.to_ascii_lowercase();
        if !["lobby", "mvp", "emote", "hovertofull"].iter().any(|w| d.contains(*w)) {
            let list = index.weapon_names.entry(skin.to_string()).or_default();
            let pkg = format!("/Game/{}", &m[1]);
            if !list.iter().any(|(_, p)| *p == pkg) {
                list.push((weapon_norm(file), pkg));
            }
        }
    }
    if is_mesh && skin.starts_with(hero) && file.contains(skin) {
        let key = format!("{dir}/{file}")
            .to_ascii_lowercase()
            .replace(&format!("{hero}_{skin}"), "{id}")
            .replace(skin, "{id}");
        if skip.iter().any(|s| key.contains(s.as_str())) { continue; }   // <-- linha nova
        let list = index.cannons.entry(skin.to_string()).or_default();
        if !list.iter().any(|(d, _)| d == &key) {
            list.push((key, format!("/Game/{}", &m[1])));
        }
        continue;
    }
}
                if let Some(m) = girl_re.captures(&path) {
                    if m[3] == m[4] {
                        index.girl.insert(m[3].to_string(), format!("/Game/{}", &m[1]));
                    }
                    continue;
                }
                let Some(m) = mesh_re.captures(&path) else { continue };                let (hero, skin) = (&m[2], &m[3]);
                if !skin.starts_with(hero) {
                    continue;
                }
                let form = match m.get(4).map(|f| f.as_str()) {
                    None => Some(0),
                    Some(f) if f.len() == 5 && f.starts_with(hero) => f[4..].parse().ok(),
                    // Some heroes number form folders as hero ids: 1011, 1012, 1013.
                    Some(f) => f.parse::<i32>().ok().and_then(|f| u8::try_from(f - hero.parse::<i32>().ok()?).ok()).filter(|f| *f < 10),
                };
                let Some(form) = form else { continue };
                let package = format!("/Game/{}", &m[1]);
                let map = if m.get(6).is_some() { &mut index.lobby } else { &mut index.meshes };
                let list = map.entry(skin.to_string()).or_default();
                // Prefer the mesh named after the skin when a form has several.
                match list.iter_mut().find(|(f, _)| *f == form) {
                    Some(slot) if m[5] == *skin && !slot.1.contains(&format!("_{skin}")) => slot.1 = package,
                    Some(_) => {}
                    None => list.push((form, package)),
                }
            }
// Fallback: same weapon folder, a single non-lobby mesh on each side, different file naming
// (e.g. Star-Lord's "Gun_R" in the default skin vs "Gun" in others).
let snapshot = index.cannons.clone();
let dir_of = |k: &str| k.split('/').next().unwrap_or("").to_string();
for (skin, list) in index.cannons.iter_mut() {
    if skin.len() != 7 || skin.ends_with("001") {
        continue;
    }
    let Some(default) = snapshot.get(&format!("{}001", &skin[..4])) else { continue };
    for (dk, _) in default.iter().filter(|(k, _)| !k.contains("_lobby")) {
        let dd = dir_of(dk);
        if default.iter().filter(|(k, _)| !k.contains("_lobby") && dir_of(k) == dd).count() != 1 {
            continue;
        }
        if list.iter().any(|(k, _)| k == dk) {
            continue;
        }
        let cands: Vec<usize> = list
            .iter()
            .enumerate()
            .filter(|(_, (k, _))| !k.contains("_lobby") && dir_of(k) == dd && !default.iter().any(|(d, _)| d == k))
            .map(|(i, _)| i)
            .collect();
        if cands.len() == 1 {
            list[cands[0]].0 = dk.clone();
        }
    }
}
// Weapon meshes the default skin names after the ability rather than the skin id (Rocket's
// SK_Device_Up_102341, SK_102351_Super_Power_Amplifier01): a skin's mesh with the same name
// (SK_1023002_Device_Up) gets the same key "~<letters>", so it is moved onto that mesh.
// RS_NAMED_WEAPONS: hero ids separated by commas, or "all" ("0" turns it off); on for 1023.
{
    let wanted = std::env::var("RS_NAMED_WEAPONS").unwrap_or_else(|_| "1023".to_string());
    let wanted = wanted.trim().to_ascii_lowercase();
    let named = index.weapon_names.clone();
    let before = index.cannons.clone(); // the default's list as the file names gave it
    let skins: Vec<String> = index.cannons.keys().cloned().collect();
    for skin in skins {
        if skin.len() != 7 || skin.ends_with("001") {
            continue;
        }
        let hero = &skin[..4];
        if wanted == "0" || !(wanted == "all" || wanted.split(',').any(|h| h.trim() == hero)) {
            continue;
        }
        let default_id = format!("{hero}001");
        let Some(dnames) = named.get(&default_id) else { continue };
        let default_list = before.get(&default_id).cloned().unwrap_or_default();
        let mut adds: Vec<(String, String)> = vec![];
        if let Some(list) = index.cannons.get_mut(&skin) {
            for entry in list.iter_mut() {
                if entry.0.contains("_lobby")
                    || entry.0.starts_with('~')
                    || default_list.iter().any(|(k, _)| *k == entry.0)
                {
                    continue;
                }
                let norm = weapon_norm(entry.1.rsplit('/').next().unwrap_or(""));
                let cands: Vec<&(String, String)> = dnames.iter().filter(|(n, _)| *n == norm).collect();
                if norm.is_empty() || cands.len() != 1 || default_list.iter().any(|(_, p)| *p == cands[0].1) {
                    continue;
                }
                let key = format!("~{norm}");
                adds.push((key.clone(), cands[0].1.clone()));
                entry.0 = key;
            }
        }
        if !adds.is_empty() {
            let d = index.cannons.entry(default_id).or_default();
            for a in adds {
                if !d.iter().any(|(k, _)| *k == a.0) {
                    d.push(a);
                }
            }
        }
    }
}
            for list in index.meshes.values_mut().chain(index.lobby.values_mut()) {
                list.sort();
            }
            index
        })
    }

    /// Convert one package to legacy .uasset/.uexp/.ubulk under `out_dir`, mirroring
    /// its pak path (Marvel/Content/...). Returns the written .uasset path.
    pub fn extract_package(&self, package: &str, out_dir: &Path) -> Result<PathBuf> {
        use retoc::asset_conversion::{FZenPackageContext, build_legacy};
        let id = package_id(package);
        let chunk_path = self
            .store
            .chunk_path(bundle_chunk(id))
            .with_context(|| format!("{package} not found in game files"))?;
        let rel = chunk_path.trim_start_matches("../../../");
        // Only warnings and errors (retoc logs one info line per package).
        let log = retoc::logging::Log::new(
            retoc::logging::LogLevel::Warning,
            Arc::new(retoc::logging::StdoutLogBackend {}),
        );
        let ctx = FZenPackageContext::create(
            &self.store,
            None,
            &log,
            Some(retoc::build_verse_cell_store(&vec![])),
        );
        build_legacy(
            &ctx,
            id,
            retoc::UEPath::new(rel),
            &retoc::FSFileWriter::new(out_dir),
        )
        .with_context(|| format!("converting {package}"))?;
        Ok(out_dir.join(rel))
    }
}

/// Key for the classic .pak files. NetEase's AES reads the key and data as
/// little-endian words; repak-rivals swaps the data words, so swap the key here.
fn pak_key() -> Result<aes::Aes256> {
    use aes::cipher::KeyInit;
    let mut bytes = hex::decode(AES_KEY.trim_start_matches("0x"))?;
    bytes.chunks_mut(4).for_each(|w| w.reverse());
    Ok(aes::Aes256::new_from_slice(&bytes)?)
}

/// repak-rivals println!s every deleted entry while reading an index (over a
/// million lines for the patch pak), so mute stdout around it.
/// ponytail: process-wide fd swap; drop it once repak-rivals stops printing.
#[cfg(unix)]
fn quiet_stdout<R>(f: impl FnOnce() -> R) -> R {
    use std::io::Write;
    // SAFETY: plain fd juggling on stdout; restored before returning.
    unsafe {
        let saved = libc::dup(1);
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
        libc::dup2(null, 1);
        libc::close(null);
        let r = f();
        let _ = std::io::stdout().flush();
        libc::dup2(saved, 1);
        libc::close(saved);
        r
    }
}
#[cfg(not(unix))] // release builds have no console on Windows
fn quiet_stdout<R>(f: impl FnOnce() -> R) -> R {
    f()
}

fn package_id(package: &str) -> FPackageId {
    let utf16: Vec<u8> = package
        .to_ascii_lowercase()
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    FPackageId(cityhasher::hash(utf16))
}

fn bundle_chunk(id: FPackageId) -> FIoChunkId {
    FIoChunkId::from_package_id(id, 0, EIoChunkType::ExportBundleData)
}

/// Same ordering as retoc's directory backend: global first, then patch (`_N_P`) over base.
fn container_priority(name: &str) -> (bool, u32, &str) {
    let mut base = name;
    let mut version = 0;
    if let Some(n) = base.strip_suffix("_P") {
        base = n;
        version = 1;
        if let Some((n, v)) = base.rsplit_once('_')
            && let Ok(v) = v.parse::<u32>()
        {
            base = n;
            version = v + 2;
        }
    }
    (name == "global", version, base)
}

/// retoc's multi-container backend, minus the all-or-nothing open.
#[derive(Default)]
struct Store {
    containers: Vec<Box<dyn IoStoreTrait>>,
}

impl IoStoreTrait for Store {
    fn container_name(&self) -> &str {
        "VIRTUAL"
    }
    fn container_file_version(&self) -> Option<EIoStoreTocVersion> {
        // The game's own containers (an RS_OVERLAY mod sits in front).
        self.containers
            .last()
            .and_then(|c| c.container_file_version())
    }
    fn container_header_version(&self) -> Option<EIoContainerHeaderVersion> {
        self.containers
            .iter()
            .find_map(|c| c.container_header_version())
    }
    fn print_info(&self, depth: usize) {
        for c in &self.containers {
            c.print_info(depth);
        }
    }
    fn read(&self, mut chunk_id: FIoChunkId) -> Result<Vec<u8>> {
        if let Some(v) = self.container_file_version() {
            chunk_id = chunk_id.with_version(v);
        }
        self.containers
            .iter()
            .find(|c| c.has_chunk_id(chunk_id))
            .with_context(|| format!("{chunk_id:?} not found"))?
            .read(chunk_id)
    }
    fn read_raw(&self, id: FIoChunkIdRaw) -> Result<Vec<u8>> {
        self.containers
            .iter()
            .find(|c| c.has_chunk_id_raw(id))
            .with_context(|| format!("{id:?} not found"))?
            .read_raw(id)
    }
    fn has_chunk_id(&self, id: FIoChunkId) -> bool {
        self.containers.iter().any(|c| c.has_chunk_id(id))
    }
    fn has_chunk_id_raw(&self, id: FIoChunkIdRaw) -> bool {
        self.containers.iter().any(|c| c.has_chunk_id_raw(id))
    }
    fn chunks(&self) -> Box<dyn Iterator<Item = ChunkInfo<'_>> + Send + '_> {
        let mut seen = HashSet::new();
        Box::new(self.chunks_all().filter(move |c| seen.insert(c.id())))
    }
    fn chunks_all(&self) -> Box<dyn Iterator<Item = ChunkInfo<'_>> + Send + '_> {
        Box::new(self.containers.iter().flat_map(|c| c.chunks_all()))
    }
    fn packages(&self) -> Box<dyn Iterator<Item = PackageInfo<'_>> + Send + '_> {
        Box::new(self.containers.iter().flat_map(|c| c.packages()))
    }
    fn packages_all(&self) -> Box<dyn Iterator<Item = PackageInfo<'_>> + Send + '_> {
        let mut seen = HashSet::new();
        Box::new(self.packages().filter(move |p| seen.insert(p.id())))
    }
    fn child_containers(&self) -> Box<dyn Iterator<Item = &dyn IoStoreTrait> + '_> {
        Box::new(self.containers.iter().map(Box::as_ref))
    }
    fn chunk_path(&self, id: FIoChunkId) -> Option<String> {
        self.containers.iter().find_map(|c| c.chunk_path(id))
    }
    fn package_store_entry(&self, id: FPackageId) -> Option<StoreEntry> {
        self.containers
            .iter()
            .find_map(|c| c.package_store_entry(id))
    }
    fn lookup_package_redirect(&self, id: FPackageId) -> Option<FPackageId> {
        self.containers
            .iter()
            .find_map(|c| c.lookup_package_redirect(id))
    }
}
#[cfg(test)]
#[test]
#[ignore]
fn tmp_mvp_assets() {
    let g = Game::open(Path::new(&crate::settings::Settings::load().game_paks_dir)).unwrap();
    for q in ["1035302306", "1035001301", "1035302301"] {
        let hits: Vec<String> = g
            .packages_under("/Game/")
            .into_iter()
            .filter(|p| p.contains(q))
            .collect();
        println!("A {q}: {} packages", hits.len());
        for h in hits
            .iter()
            .filter(|h| !h.contains("/Weapons/") && !h.contains("/Particles/"))
            .take(25)
        {
            println!("A   {h}");
        }
    }
}
/// The gallery table mod hands Venom's default skin row Gummy Surprise's pose
/// actor: in the packed zen table the two names trade indexes, while the rows
/// keep referencing the same indexes.
#[cfg(test)]
#[test]
#[ignore]
fn gallery_table_swaps_show_actors() {
    let g = Game::open(Path::new(&crate::settings::Settings::load().game_paks_dir)).unwrap();
    let root = PathBuf::from("target/gz");
    let _ = std::fs::remove_dir_all(&root);
    crate::swap::write_gallery_table(
        &g,
        &root.join("work"),
        &root,
        &[("1035001".into(), "1035302".into())],
    )
    .unwrap();
    let t = "/Game/Marvel/Data/DataTable/HeroGallery/UISkinTable";
    let id = package_id(t);
    let ours = iostore::open(
        root.join("RivalsSwapper_GalleryTable_9999999_P.utoc"),
        Arc::new(Config::default()),
    )
    .unwrap();
    let mut seen = vec![];
    for store in [&g.store as &dyn IoStoreTrait, ours.as_ref()] {
        let d = store.read(bundle_chunk(id)).unwrap();
        let h = retoc::zen::FZenPackageHeader::deserialize(
            &mut Cursor::new(&d),
            store.package_store_entry(id),
            store.container_file_version().unwrap(),
            store.container_header_version().unwrap(),
            None,
        )
        .unwrap();
        let names = h.name_map.copy_raw_names();
        let payload = &d[h.summary.header_size as usize..];
        for n in [
            "/Game/Marvel/Characters/1035/1035001/1035001_LikeBP",
            "/Game/Marvel/Characters/1035/1035302/1035302_LikeBP",
        ] {
            let i = names.iter().position(|x| x == n);
            let refs = i.map(|i| {
                (0..payload.len() - 8)
                    .filter(|&o| {
                        u32::from_le_bytes(payload[o..o + 4].try_into().unwrap()) == i as u32
                            && u32::from_le_bytes(payload[o + 4..o + 8].try_into().unwrap()) == 0
                    })
                    .collect::<Vec<_>>()
            });
            seen.push((i.unwrap(), refs.unwrap()));
        }
    }
    // game: (default idx, refs), (skin idx, refs); ours: swapped indexes, same refs.
    assert_eq!((seen[2].0, &seen[2].1), (seen[1].0, &seen[1].1));
    assert_eq!((seen[3].0, &seen[3].1), (seen[0].0, &seen[0].1));
    let _ = std::fs::remove_dir_all(&root);
}

/// Emote swap: in Venom's emote table the default emote and Sugar Anxiety trade
/// keys (indexes in the packed zen tables), in matches and in the lobby. With no
/// choices the mods are removed.
#[cfg(test)]
#[test]
#[ignore]
fn emote_tables_swap() {
    let g = Game::open(Path::new(&crate::settings::Settings::load().game_paks_dir)).unwrap();
    let root = PathBuf::from("target/test_emotes");
    let _ = std::fs::remove_dir_all(&root);
    let choices = [("1035001".to_string(), "1035302209".to_string())];
    assert_eq!(
        crate::swap::write_emote_tables(&g, &root.join("work"), &root, &choices).unwrap(),
        1
    );
    let zen = |utoc: &str, package: &str| -> (Vec<String>, Vec<u8>) {
        let id = package_id(package);
        let store: Box<dyn IoStoreTrait> = if utoc.is_empty() {
            Box::new(Store { containers: vec![] })
        } else {
            iostore::open(root.join(utoc), Arc::new(Config::default())).unwrap()
        };
        let store: &dyn IoStoreTrait = if utoc.is_empty() {
            &g.store
        } else {
            store.as_ref()
        };
        let d = store.read(bundle_chunk(id)).unwrap();
        let h = retoc::zen::FZenPackageHeader::deserialize(
            &mut Cursor::new(&d),
            store.package_store_entry(id),
            store.container_file_version().unwrap(),
            store.container_header_version().unwrap(),
            None,
        )
        .unwrap();
        (
            h.name_map.copy_raw_names(),
            d[h.summary.header_size as usize..].to_vec(),
        )
    };
    let table = "/Game/Marvel/Characters/1035/1035001/1035001_EmoteResTable";
    let (orig, _) = zen("", table);
    let (ours, _) = zen("RivalsSwapper_Emotes_1035_9999999_P.utoc", table);
    let at = |names: &[String], n: &str| names.iter().position(|x| x == n).unwrap();
    assert_eq!(at(&orig, "1035001201"), at(&ours, "1035302209"));
    assert_eq!(at(&orig, "1035302209"), at(&ours, "1035001201"));
    let ui = "/Game/Marvel/Data/DataTable/UI/HeroSkin/UIHeroEmoteTable";
    let (orig, _) = zen("", ui);
    let (ours, payload) = zen("RivalsSwapper_EmoteUITable_9999999_P.utoc", ui);
    assert_eq!(at(&orig, "10350012010"), at(&ours, "10353022090"));
    // Sugar Anxiety's row, now under the default key, names the default skin.
    let row = &payload[crate::swap::table_row(&ours, &payload, "10350012010").unwrap()];
    let has = |s: &str| {
        row.windows(crate::swap::fstring(s).len())
            .any(|w| w == crate::swap::fstring(s).as_slice())
    };
    assert!(has("MarvelItemTable_1035302209_ItemName") && has("1035001") && !has("1035302"));
    crate::swap::write_emote_tables(&g, &root.join("work"), &root, &[]).unwrap();
    assert!(
        std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().ends_with(".utoc"))
    );
    let _ = std::fs::remove_dir_all(&root);
}

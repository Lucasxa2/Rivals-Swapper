//! Swap pipeline: extract the source skin's mesh, move it onto the default
//! skin's own mesh path (package and object renamed to match), then pack it
//! into ~mods with UAssetTool (which applies the Rivals-specific fixes). The game
//! then draws it whenever the default skin is equipped; nothing runs in-game.
//! Mods under /Game/Marvel/Characters load as-is with the community UTOC
//! signature bypass, so no encryption is needed.
//!
//! Retexture skins have no mesh: their ChildBP inherits a mesh skin's ChildBP
//! and overrides its material slots. Those are swapped as a copy of the parent
//! mesh whose material imports point at the retexture's (vanilla) materials.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::command;
use crate::db::{Character, Skin};
use crate::game::Game;
use crate::settings::SwapRecord;

pub fn mod_files(mods_dir: &Path, mod_name: &str) -> [PathBuf; 3] {
    ["pak", "utoc", "ucas"].map(|ext| mods_dir.join(format!("{mod_name}_9999999_P.{ext}")))
}

/// What a swap brings along besides the model.
#[derive(Clone, Copy)]
pub struct SwapOptions {
    /// The skin's own ability sound effects (when it has them).
    pub sounds: bool,
    /// The skin's own ability VFX (gameplay cues, when it has them).
    pub effects: bool,
    /// The default MVP plays the skin's own MVP, whole scene (when it ships one),
    /// through the shared MVP table.
    pub mvp: bool,
}

fn safe_mod_name(name: &str) -> String {
    name.replace(' ', "_")
        .chars()
        .filter(|c| !r#"<>:"/\|?*"#.contains(*c))
        .collect()
}

pub fn create(
    game: &Game,
    work_dir: &Path,
    mods_dir: &Path,
    character: &Character,
    skin: &Skin,
    options: SwapOptions,
    log: &dyn Fn(String),
) -> Result<SwapRecord> {
    // Every line of the swap log is also written to %LOCALAPPDATA%\RivalsSwapper\last_swap.log
    // (easier to send than copying from the window).
    let log_file = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("RivalsSwapper")
        .join("last_swap.log");
    if let Some(dir) = log_file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&log_file, "");
    let log_to_file = |m: String| {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&log_file) {
            let _ = writeln!(f, "{m}");
        }
        log(m)
    };
    let log: &dyn Fn(String) = &log_to_file;
    let (char_id, source_id, target_id) =
        (&character.char_id, &skin.id, &character.default_skin_id);
    let mod_name = safe_mod_name(&format!("{}_{}", character.name, skin.name));

    let _ = std::fs::remove_dir_all(work_dir);
    let result = (|| {
        if game.overlay_count() > 0 {
            log(format!(
                "  Overlay: {} mod container(s) loaded",
                game.overlay_count()
            ));
        }
        let index = game.skins();
        let retexture = if index.meshes.contains_key(source_id) {
            None
        } else {
            log(format!(
                "{} is a recolor, finding its base mesh...",
                skin.name
            ));
            Some(retexture_source(
                game,
                &work_dir.join("bp"),
                char_id,
                source_id,
            )?)
        };
        let mesh_skin = retexture.as_ref().map_or(source_id, |r| &r.base_skin);
        let meshes = index
            .meshes
            .get(mesh_skin)
            .context("This skin's mesh wasn't found in the game files.")?;
        let targets = index
            .meshes
            .get(target_id)
            .context("The default skin's mesh wasn't found in the game files.")?;

        let content_dir = work_dir.join("staging/Marvel/Content");
        // Skin UI widgets go into a container of their own (see "Ability UI" below).
        let ui_content_dir = work_dir.join("staging_ui/Marvel/Content");
        let ui_mod_name = format!("RivalsSwapper_SkinUI_{}", &target_id[..4]);
        for f in mod_files(mods_dir, &ui_mod_name) {
            let _ = std::fs::remove_file(f);
        }
        let none = vec![];
        let lobby_meshes = index.lobby.get(mesh_skin).unwrap_or(&none);
        let lobby_targets = index.lobby.get(target_id).unwrap_or(&none);
        // In-game meshes first, then the lobby (menu) models. Multi-form heroes:
        // each form's mesh replaces the default mesh of that form.
        let mut packed = vec![];
        for (sources, targets, lobby) in [
            (meshes, targets, false),
            (lobby_meshes, lobby_targets, true),
        ] {
            for (form, package) in sources {
                let Some((_, target)) = targets.iter().find(|(f, _)| f == form) else {
                    if !lobby {
                        log(format!(
                            "  Skipping form {form}: the default skin has no mesh for it"
                        ));
                    }
                    continue;
                };
                let mesh_name = package.rsplit('/').next().unwrap_or(package);
                let renames = match &retexture {
                    Some(r) if lobby && r.lobby_materials.is_empty() => {
                        log("  Lobby model kept as is: this recolor has no lobby materials".into());
                        continue;
                    }
                    _ => {
                        log(format!(
                            "Extracting {mesh_name}{}{}...",
                            if *form > 0 {
                                format!(" (form {form})")
                            } else {
                                String::new()
                            },
                            if game.from_overlay(package) {
                                " [mod]"
                            } else {
                                ""
                            }
                        ));
                        let mesh = game.extract_package(package, &work_dir.join("extract"))?;
                        let renames = match &retexture {
                            Some(r) => {
                                let materials = if lobby {
                                    &r.lobby_materials
                                } else {
                                    &r.materials
                                };
                                let renames = material_renames(&names(&mesh)?, materials, lobby);
                                ensure!(
                                    lobby || !renames.is_empty() || meshes.len() > 1,
                                    "None of {}'s materials match the slots of {mesh_name}.",
                                    skin.name
                                );
                                log(format!(
                                    "  {} of {} materials applied",
                                    renames.len() / 2,
                                    materials.len()
                                ));
                                renames
                            }
                            None => HashMap::new(),
                        };
                        if !lobby && *form == 0 && feature("RS_SK_DIFF", false) {
                            // Diagnostic: names (bones, sockets, curves) the skin's mesh
                            // has and the default's doesn't, and vice versa.
                            match game.extract_package(target, &work_dir.join("extract_default")) {
                                Ok(def) => {
                                    let a: std::collections::BTreeSet<String> = names(&mesh)?
                                        .into_iter()
                                        .filter(|n| !n.starts_with('/'))
                                        .collect();
                                    let b: std::collections::BTreeSet<String> = names(&def)?
                                        .into_iter()
                                        .filter(|n| !n.starts_with('/'))
                                        .collect();
                                    let only_skin: Vec<&String> = a.difference(&b).collect();
                                    let only_def: Vec<&String> = b.difference(&a).collect();
                                    log(format!(
                                        "  SK diff {mesh_name}: {} name(s) only in the skin: {:?}",
                                        only_skin.len(),
                                        only_skin.iter().take(150).collect::<Vec<_>>()
                                    ));
                                    log(format!(
                                        "  SK diff {mesh_name}: {} name(s) only in the default: {:?}",
                                        only_def.len(),
                                        only_def.iter().take(150).collect::<Vec<_>>()
                                    ));
                                }
                                Err(e) => log(format!(
                                    "  SK diff: could not extract the default mesh: {e:#}"
                                )),
                            }
                        }
                        stage(&mesh, &content_dir, target)?;
                        renames
                    }
                };
                let dst = content_dir.join(target.trim_start_matches("/Game/"));
                let old = relocate_package(&dst.with_extension("uasset"), target, &renames)?;
                log(format!(
                    "  {}: {old} -> {target}",
                    if lobby { "Lobby" } else { "Mesh" }
                ));
                if !lobby {
                    packed.push((*form, target.clone()));
                }
            }
        }
        // Peni's pilot ("Girl" mesh): the emote montages spawn the default skin's
        // Girl, so the skin's Girl takes its place, as the main mesh does.
        if retexture.is_none() {
            if let (Some(package), Some(target)) =
                (index.girl.get(mesh_skin), index.girl.get(target_id))
            {
                let name = package.rsplit('/').next().unwrap_or(package);
                log(format!("Extracting {name}..."));
                let girl = game.extract_package(package, &work_dir.join("extract"))?;
                stage(&girl, &content_dir, target)?;
                let dst = content_dir.join(target.trim_start_matches("/Game/"));
                let old = relocate_package(&dst.with_extension("uasset"), target, &HashMap::new())?;
                log(format!("  Girl: {old} -> {target}"));
            }
        }
        // Weapons. The lobby show actor and the match load the default skin's weapon
        // meshes and materials, so the skin's take their place: meshes are moved onto
        // the default skin's paths, then material instances are copied over the default
        // ones (a skin MI that has the default MI as its parent gets that parent
        // re-pointed at a `_Base` copy, otherwise it would be its own parent).
        let weapons_on = std::env::var_os("RS_NO_WEAPONS").is_none()
            && (std::env::var_os("RS_FORCE_WEAPONS").is_some()
                || !WEAPON_SWAP_BLOCKLIST
                    .iter()
                    .any(|h| target_id.starts_with(h)));
        // First-person meshes already replaced by the skin's mesh (unless RS_NO_MESH_1P): the
        // recolor pass below must not put the default mesh back.
        let mut mirrored_1p: std::collections::HashSet<String> = Default::default();
        // Weapons whose skin mesh lists its material slots in another order than the
        // default's (unless RS_NO_SLOT_ORDER): "<weapon dir>[/lobby]/<skin slot>" -> default slot.
        // The game fills the default mesh's slots by position, so the skin's MIs have
        // to go where their slot sits on the default mesh, not where their name says.
        let mut slot_map: HashMap<String, String> = HashMap::new();
        if retexture.is_none() && weapons_on {
            if let (Some(src_cannons), Some(dst_cannons)) =
                (index.cannons.get(mesh_skin), index.cannons.get(target_id))
            {
                // Debug: skip meshes whose material count differs from the default's.
                let strict_layout = std::env::var_os("RS_STRICT_LAYOUT").is_some();
                let mesh_1p = std::env::var_os("RS_NO_MESH_1P").is_none();
                let slot_order = std::env::var_os("RS_NO_SLOT_ORDER").is_none();
                for (dir, package) in src_cannons {
                    let Some((_, target)) = dst_cannons.iter().find(|(d, _)| d == dir) else {
                        continue;
                    };
                    let name = package.rsplit('/').next().unwrap_or(package);
                    // The fox spirit's mesh (White Fox): the skin's is the ult's nine-tailed
                    // fox, but the default mesh is also what the secondary fire spawns as a small
                    // translucent fox. Put over the default's path it makes that one the big
                    // orange fox too, so the default stays (RS_CANNON_SKIP=word,word replaces
                    // the list, "none" moves every weapon as before).
                    let skip_list = std::env::var("RS_CANNON_SKIP")
                        .unwrap_or_else(|_| "SpiritualFox".to_string());
                    // Static meshes (SM_WP_...): the engine failed to load the copy's BodySetup
                    // (Black Widow Frostbite Fairy's Stick_R: "Serial size mismatch" at selection),
                    // so the default's stays (RS_CANNON_STATIC=1 moves them anyway).
                    if name.starts_with("SM_") && !feature("RS_CANNON_STATIC", false) {
                        log(format!(
                            "  Cannon skipped: {name} (static mesh; RS_CANNON_STATIC=1 moves it)"
                        ));
                        continue;
                    }
                    if skip_list
                        .split(',')
                        .map(str::trim)
                        .filter(|w| !w.is_empty() && !w.eq_ignore_ascii_case("none"))
                        .any(|w| name.to_ascii_lowercase().contains(&w.to_ascii_lowercase()))
                    {
                        log(format!(
                            "  Cannon skipped: {name} (the default's stays; RS_CANNON_SKIP)"
                        ));
                        continue;
                    }
                    log(format!(
                        "Extracting {name}{}...",
                        if game.from_overlay(package) {
                            " [mod]"
                        } else {
                            ""
                        }
                    ));
                    let cannon = game.extract_package(package, &work_dir.join("extract"))?;
                    if strict_layout {
                        let stock =
                            game.extract_package(target, &work_dir.join("extract_default"))?;
                        let (a, b) = (mi_count(&names(&cannon)?), mi_count(&names(&stock)?));
                        if a != b {
                            log(format!(
                                "  Skipped {name}: material layout differs from the default weapon (skin {a} vs default {b})"
                            ));
                            continue;
                        }
                    }
                    stage(&cannon, &content_dir, target)?;
                    let dst = content_dir.join(target.trim_start_matches("/Game/"));
                    let old =
                        relocate_package(&dst.with_extension("uasset"), target, &HashMap::new())?;
                    log(format!("  Cannon: {old} -> {target}"));

                    // (RS_NO_SLOT_ORDER turns it off): compare the two meshes' material slot
                    // order; when it differs, pair the MIs by position.
                    if slot_order {
                        let stock =
                            game.extract_package(target, &work_dir.join("extract_default"))?;
                        let ((sa, how), (sb, _)) = (mi_slots(&cannon)?, mi_slots(&stock)?);
                        log(format!(
                            "  Slots {name} ({how}): skin {sa:?} / default {sb:?}"
                        ));
                        if how == "imports" && std::env::var_os("RS_SLOT_DEBUG").is_some() {
                            log(format!("  Slots debug: {}", slot_debug(&cannon)));
                        }
                        if sa.len() >= 2 && sa.len() == sb.len() && sa != sb {
                            let lobby = if dir.contains("_lobby") { "/lobby" } else { "" };
                            let wd = format!("{}{lobby}", weapon_dir(package));
                            for (s, d) in sa.iter().zip(&sb) {
                                slot_map.insert(format!("{wd}/{s}"), d.clone());
                            }
                            log("  Slot order differs: pairing by position".into());
                        }
                    }

                    // (RS_NO_MESH_1P turns it off): the skin ships no first-person mesh of its
                    // own (e.g. Punisher's Turret_1P), but the game shows the skin's main
                    // mesh there. Put it on the default's single `<dir>_1P` mesh as well,
                    // bound to that mesh's skeleton.
                    if mesh_1p {
                        let d1 = format!("{}_1p", dir.split('/').next().unwrap_or(""));
                        let in_dir = |k: &String| k.split('/').next() == Some(d1.as_str());
                        let has_own = src_cannons.iter().any(|(k, _)| in_dir(k));
                        let twins: Vec<&String> = dst_cannons
                            .iter()
                            .filter(|(k, _)| !k.contains("_lobby") && in_dir(k))
                            .map(|(_, p)| p)
                            .collect();
                        if let ([t1], false) = (twins.as_slice(), has_own) {
                            let t1: &str = t1.as_str();
                            let skel = format!("{t1}_Skeleton");
                            let short = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
                            let mut renames: HashMap<String, String> = HashMap::new();
                            for n in names(&cannon)? {
                                if n.ends_with("_Skeleton") && n.contains("/Meshes/") {
                                    renames.insert(short(&n), short(&skel));
                                    renames.insert(n, skel.clone());
                                }
                            }
                            stage(&cannon, &content_dir, t1)?;
                            let p = content_dir
                                .join(t1.trim_start_matches("/Game/"))
                                .with_extension("uasset");
                            let old = relocate_package(&p, t1, &renames)?;
                            log(format!("  Cannon (1P): {old} -> {t1}"));
                            mirrored_1p.insert(t1.to_string());
                        }
                    }
                }
            }
        }

        // Weapon material instances: the skin's MI replaces the default skin's MI that
        // the game applies to the weapon (paired by name, then by weapon folder).
        if weapons_on {
            // Debug: comma-separated substrings of default MI paths to leave alone.
            let skip_mi: Vec<String> = std::env::var("RS_SKIP_MI")
                .unwrap_or_default()
                .to_ascii_lowercase()
                .split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            for (src_map, dst_map) in [
                (
                    index.weapon_mats.get(source_id),
                    index.weapon_mats.get(target_id),
                ),
                (
                    index.weapon_mats_lobby.get(source_id),
                    index.weapon_mats_lobby.get(target_id),
                ),
            ] {
                let (Some(src), Some(dst)) = (src_map, dst_map) else {
                    continue;
                };
                let dst_lower: std::collections::HashSet<String> =
                    dst.values().map(|p| p.to_ascii_lowercase()).collect();
                let mut used: std::collections::HashSet<&String> = Default::default();
                let mut made: std::collections::HashSet<String> = Default::default();
                let mut slots: Vec<&String> = src.keys().collect();
                slots.sort();
                for slot in slots {
                    let src_pkg = &src[slot];
                    let by_position = {
                        let lobby = if src_pkg.to_ascii_lowercase().contains("/lobby/") {
                            "/lobby"
                        } else {
                            ""
                        };
                        slot_map
                            .get(&format!("{}{lobby}/{slot}", weapon_dir(src_pkg)))
                            .and_then(|d| dst.get(d))
                    };
                    let dst_pkg = match by_position.or_else(|| dst.get(slot)) {
                        Some(p) => p,
                        None => {
                            let k = mi_key(slot);
                            let mut c: Vec<&String> = dst
                                .iter()
                                .filter(|(s, _)| mi_key(s) == k)
                                .map(|(_, p)| p)
                                .collect();
                            if c.len() != 1 {
                                // Same weapon folder, default MI named after the folder.
                                let wd = weapon_dir(src_pkg);
                                c = dst
                                    .iter()
                                    .filter(|(s, p)| {
                                        !wd.is_empty()
                                            && weapon_dir(p) == wd
                                            && s.to_ascii_lowercase().contains(wd.as_str())
                                    })
                                    .map(|(_, p)| p)
                                    .collect();
                            }
                            if c.len() != 1 {
                                continue;
                            }
                            c[0]
                        }
                    };
                    if skip_mi
                        .iter()
                        .any(|s| dst_pkg.to_ascii_lowercase().contains(s.as_str()))
                    {
                        continue;
                    }
                    if !used.insert(dst_pkg) {
                        continue;
                    }
                    let mi = game.extract_package(src_pkg, &work_dir.join("extract"))?;
                    // Skin MIs often have the default MI as their parent: copy the default
                    // MI to `<name>_Base` and point the skin MI at it.
                    let nm = names(&mi)?;
                    let parents: Vec<&String> = nm
                        .iter()
                        .filter(|n| dst_lower.contains(&n.to_ascii_lowercase()))
                        .collect();
                    let mut renames: HashMap<String, String> = HashMap::new();
                    for par in parents {
                        let Some(def_pkg) = dst.values().find(|p| p.eq_ignore_ascii_case(par))
                        else {
                            continue;
                        };
                        let base_pkg = format!("{def_pkg}_Base");
                        if made.insert(base_pkg.clone()) {
                            let def =
                                game.extract_package(def_pkg, &work_dir.join("extract_default"))?;
                            stage(&def, &content_dir, &base_pkg)?;
                            let bp = content_dir
                                .join(base_pkg.trim_start_matches("/Game/"))
                                .with_extension("uasset");
                            relocate_package(&bp, &base_pkg, &HashMap::new())?;
                            log(format!("  Weapon MI base: {def_pkg} -> {base_pkg}"));
                        }
                        let short = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
                        renames.insert(par.clone(), base_pkg.clone());
                        renames.insert(short(par.as_str()), short(base_pkg.as_str()));
                    }
                    stage(&mi, &content_dir, dst_pkg)?;
                    let p = content_dir
                        .join(dst_pkg.trim_start_matches("/Game/"))
                        .with_extension("uasset");
                    let old = relocate_package(&p, dst_pkg, &renames)?;
                    log(format!("  Weapon MI: {old} -> {dst_pkg}"));

                    // Some default cues override a weapon's material by path (Rocket's E cue sets
                    // DownMesh's Materials_SoftPtr to MI_1023001_Device_Weapon_01) while the skin's
                    // mesh uses another MI (Device_Weapon_02): the base kept the default colors.
                    // RS_MI_ALIAS="from>to,..." (substrings of the default MI path) also gives the
                    // skin's MI to the sibling default MI; Rocket defaults to _02 -> _01.
                    let alias_cfg = match std::env::var("RS_MI_ALIAS") {
                        Ok(v) => v,
                        Err(_) if target_id.starts_with("1023") => {
                            "MI_1023001_Device_Weapon_02>MI_1023001_Device_Weapon_01".to_string()
                        }
                        Err(_) => String::new(),
                    };
                    for rule in alias_cfg.split(',').filter(|r| r.contains('>')) {
                        let Some((from, to)) = rule.trim().split_once('>') else {
                            continue;
                        };
                        if from.is_empty() || !dst_pkg.contains(from) {
                            continue;
                        }
                        let alias_pkg = dst_pkg.replace(from, to);
                        let Some(alias_pkg) = dst
                            .values()
                            .find(|p| p.eq_ignore_ascii_case(&alias_pkg))
                            .filter(|p| *p != dst_pkg)
                        else {
                            continue;
                        };
                        if skip_mi
                            .iter()
                            .any(|s| alias_pkg.to_ascii_lowercase().contains(s.as_str()))
                            || !used.insert(alias_pkg)
                        {
                            continue;
                        }
                        stage(&mi, &content_dir, alias_pkg)?;
                        let p = content_dir
                            .join(alias_pkg.trim_start_matches("/Game/"))
                            .with_extension("uasset");
                        let old = relocate_package(&p, alias_pkg, &renames)?;
                        log(format!("  Weapon MI (alias): {old} -> {alias_pkg}"));
                    }

                    // The first-person twin (".../Weapons/<dir>_1P/...", same MI name) is what
                    // the game shows once you take control of the weapon: give it the skin's
                    // MI too. `RS_SKIP_MI=_1p` leaves these alone.
                    if let Some(p1) = index
                        .weapon_mats_1p
                        .get(target_id)
                        .zip(first_person_key(dst_pkg))
                        .and_then(|(m, k)| m.get(&k))
                    {
                        if !skip_mi
                            .iter()
                            .any(|s| p1.to_ascii_lowercase().contains(s.as_str()))
                        {
                            stage(&mi, &content_dir, p1)?;
                            let p = content_dir
                                .join(p1.trim_start_matches("/Game/"))
                                .with_extension("uasset");
                            let old = relocate_package(&p, p1, &renames)?;
                            log(format!("  Weapon MI (1P): {old} -> {p1}"));
                        }
                    }
                }
            }
        }

        // Black Widow Frostbite Fairy: the default weapon cue applies MI_1033001_ElectricRifle_Weapon_02
        // and _01 (by path, in that slot order) to the rifle; the skin's rifle has its own slots
        // (_01, _02 first), so the default MIs take the skin's by slot position.
        if weapons_on && source_id.starts_with("1033003") && feature("RS_RIFLE_MI", true) {
            let from = "/Game/Marvel/Characters/1033/1033003/Weapons/ElectricRifle_FFP/Materials/MI_1033003_ElextrucRifle_Weapon";
            let to = "/Game/Marvel/Characters/1033/1033001/Weapons/ElectricRifle_FPP/Materials/MI_1033001_ElectricRifle_Weapon";
            for (src_suffix, dst_suffix) in [("_01", "_02"), ("_02", "_01")] {
                let src_pkg = format!("{from}{src_suffix}");
                let dst_pkg = format!("{to}{dst_suffix}");
                match game.extract_package(&src_pkg, &work_dir.join("extract")) {
                    Ok(mi) => {
                        stage(&mi, &content_dir, &dst_pkg)?;
                        let p = content_dir
                            .join(dst_pkg.trim_start_matches("/Game/"))
                            .with_extension("uasset");
                        let old = relocate_package(&p, &dst_pkg, &HashMap::new())?;
                        log(format!("  Rifle MI: {old} -> {dst_pkg}"));
                    }
                    Err(e) => log(format!("  Rifle MI: {src_pkg} not taken: {e:#}")),
                }
            }
        }

        // Ability UI the skin has its own widgets for (Black Widow's ult scope: reticle and
        // bullet HUD, `WBP_Reticle_103321_391033504`): the game loads the default's widgets
        // by name, so the skin's take their paths (classes renamed to the default's).
        // Off by default (the game keeps drawing the default widgets): RS_SKIN_UI=1 turns it on;
        // RS_SKIN_UI_HEROES lists the heroes (default 1033).
        if feature("RS_SKIN_UI", false) && target_id.len() >= 4 && mesh_skin.len() >= 7 {
            let hero = &target_id[..4];
            let heroes = std::env::var("RS_SKIN_UI_HEROES").unwrap_or_else(|_| "1033".into());
            if heroes.split(',').any(|h| h.trim() == hero) {
                let tag = format!("_39{}", &mesh_skin[..7]);
                let dir = format!("/Game/Marvel/UI/Blueprints/Ability/AbilityUIC/{hero}/");
                let norm = |leaf: &str| leaf.replace('_', "").to_ascii_lowercase();
                let all = game.packages_under(&dir);
                let leaf_of = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
                let defaults: Vec<&String> =
                    all.iter().filter(|p| !leaf_of(p).contains("_39")).collect();
                let separate = feature("RS_SKIN_UI_SEPARATE", true);
                let skip_ui: Vec<String> = std::env::var("RS_SKIN_UI_SKIP")
                    .unwrap_or_default()
                    .split(',')
                    .map(|k| k.trim().to_ascii_lowercase())
                    .filter(|k| !k.is_empty())
                    .collect();
                let mut made: HashSet<String> = HashSet::new();
                let mut skin_ui: Vec<&String> =
                    all.iter().filter(|p| leaf_of(p).contains(&tag)).collect();
                skin_ui.sort();
                for pkg in skin_ui {
                    let want = norm(&leaf_of(pkg).replace(&tag, ""));
                    let Some(target) = defaults.iter().find(|d| norm(&leaf_of(d)) == want) else {
                        log(format!("  Skin UI: {pkg} has no default widget"));
                        continue;
                    };
                    if skip_ui
                        .iter()
                        .any(|k| pkg.to_ascii_lowercase().contains(k.as_str()))
                    {
                        log(format!("  Skin UI: {pkg} skipped (RS_SKIN_UI_SKIP)"));
                        continue;
                    }
                    let dest = if separate {
                        &ui_content_dir
                    } else {
                        &content_dir
                    };
                    match place_blueprint(game, &work_dir, dest, pkg, target, &mut made) {
                        Ok(true) => log(format!(
                            "  Skin UI: {pkg} -> {target} (parent kept as _Base)"
                        )),
                        Ok(false) => log(format!("  Skin UI: {pkg} -> {target}")),
                        Err(e) => log(format!("  Skin UI: {pkg} not taken: {e:#}")),
                    }
                }
            }
        }

        // Weapons the skin only recolors: the default weapon mesh with the skin's materials.
        if let Some(defaults) = index.cannons.get(target_id).filter(|_| weapons_on) {
            let own = if retexture.is_none() {
                index.cannons.get(mesh_skin)
            } else {
                None
            };
            for (key, target) in defaults {
                if own.is_some_and(|o| o.iter().any(|(k, _)| k == key))
                    || mirrored_1p.contains(target)
                {
                    continue;
                }
                let lobby = key.contains("_lobby");
                let (first, second) = if lobby {
                    (
                        index.weapon_mats_lobby.get(source_id),
                        index.weapon_mats.get(source_id),
                    )
                } else {
                    (
                        index.weapon_mats.get(source_id),
                        index.weapon_mats_lobby.get(source_id),
                    )
                };
                let Some(mats) = first.or(second) else {
                    continue;
                };
                let name = target.rsplit('/').next().unwrap_or(target);
                let mesh = game.extract_package(target, &work_dir.join("extract"))?;
                let mesh_names = names(&mesh)?;
                // Some default meshes import their materials from .../Lobby/.
                let mut renames = material_renames(&mesh_names, mats, lobby);
                if renames.is_empty() {
                    renames = material_renames(&mesh_names, mats, !lobby);
                }
                if renames.is_empty() {
                    log(format!("  Weapon materials: nothing matched for {name}"));
                    continue;
                }
                stage(&mesh, &content_dir, target)?;
                let dst = content_dir.join(target.trim_start_matches("/Game/"));
                relocate_package(&dst.with_extension("uasset"), target, &renames)?;
                log(format!(
                    "  Weapon materials: {name} ({} applied)",
                    renames.len() / 2
                ));
            }
        }
        ensure!(
            !packed.is_empty(),
            "The default skin has no mesh for any of this skin's forms."
        );

        // Sound tables: the skin's own, or for a recolor its base skin's, each
        // replacing the default skin's table of the same kind.
        let sound_skin = Some(source_id)
            .filter(|s| index.sound_tables.contains_key(*s))
            .or_else(|| {
                retexture
                    .as_ref()
                    .map(|r| &r.base_skin)
                    .filter(|b| *b != target_id && index.sound_tables.contains_key(*b))
            })
            .filter(|_| options.sounds);
        if let (Some(tables), Some(defaults)) = (
            sound_skin.and_then(|s| index.sound_tables.get(s)),
            index.sound_tables.get(target_id),
        ) {
            let mut kinds: Vec<_> = tables.iter().collect();
            kinds.sort();
            for (kind, package) in kinds {
                let Some(target) = defaults.get(kind) else {
                    continue;
                };
                let table = game.extract_package(package, &work_dir.join("extract"))?;
                let dst = stage(&table, &content_dir, target)?;
                let old = relocate_package(&dst, target, &HashMap::new())?;
                log(format!("  Sounds: {old} -> {target}"));
            }
        }

        if options.sounds && feature("RS_VOICE", true) {
            let base = retexture.as_ref().map(|r| r.base_skin.as_str());
            match swap_voice(
                game,
                work_dir,
                &content_dir,
                char_id,
                source_id,
                target_id,
                base,
            ) {
                Ok(Some((owner, n))) => log(format!("  Voice: {n} line(s) take {owner}'s voice")),
                Ok(None) => log("  Voice: no voice lines to take".to_string()),
                Err(e) => log(format!("  Voice: {e:#}")),
            }
        }

        // Ability VFX: the skin's gameplay cues (or for a recolor, its base
        // skin's) replace the default skin's cues at the same paths.
        let cue_skin = Some(source_id)
            .filter(|s| index.cues.contains_key(*s))
            .or_else(|| {
                retexture
                    .as_ref()
                    .map(|r| &r.base_skin)
                    .filter(|b| *b != target_id && index.cues.contains_key(*b))
            })
            .filter(|_| options.effects);
        let cues = cue_skin.map_or_else(Vec::new, |s| {
            swappable_cues(game, &work_dir.join("cues"), s, target_id)
        });
        for (package, target) in &cues {
            let cue = game.extract_package(package, &work_dir.join("extract"))?;
            let dst = stage(&cue, &content_dir, target)?;
            relocate_package(&dst, target, &HashMap::new())?;
        }
        if !cues.is_empty() {
            log(format!("  Effects: {} ability cues", cues.len()));
        }

        // The skin's phantom blueprints (1054301_Phantom_Phoenix_ChildBP: the Phoenix form's
        // bird) sit beside the hero blueprint, outside Cues/ and the upgraded-FX folder, and
        // carry the skin's own materials and systems. Put each on the default's path
        // (re-parented when it subclasses it). The "Normal" phantom is left to the NS swap.
        // Opt-in (RS_PHANTOM=1): with it the Phoenix bird disappears (class name mismatch) or,
        // with the class renamed, the game crashes on the ult.
        if options.effects && feature("RS_PHANTOM", false) {
            let fx_skin = retexture.as_ref().map_or(source_id, |r| &r.base_skin);
            if fx_skin != target_id {
                let hero = &target_id[..4];
                let skin_dir = format!("/Game/Marvel/Characters/{hero}/{fx_skin}/");
                let def_dir = format!("/Game/Marvel/Characters/{hero}/{target_id}/");
                let defaults: HashSet<String> = game.packages_under(&def_dir).into_iter().collect();
                let mut made: HashSet<String> = HashSet::new();
                let mut skin_pkgs = game.packages_under(&skin_dir);
                skin_pkgs.sort();
                for package in skin_pkgs {
                    let Some(rest) = package
                        .strip_prefix(&skin_dir)
                        .and_then(|l| l.strip_prefix(&format!("{fx_skin}_Phantom_")))
                    else {
                        continue;
                    };
                    if !rest.ends_with("_ChildBP")
                        || rest.starts_with("Normal_")
                        || rest.contains('/')
                    {
                        continue;
                    }
                    let target = format!("{def_dir}{target_id}_Phantom_{rest}");
                    if !defaults.contains(&target) {
                        continue;
                    }
                    let inherits = place_blueprint(
                        game,
                        work_dir,
                        &content_dir,
                        &package,
                        &target,
                        &mut made,
                    )?;
                    log(format!(
                        "  Phantom: {package} -> {target}{}",
                        if inherits { " (re-parented)" } else { "" }
                    ));
                }
            }
        }

        // Experimental (RS_SUFFIX_CUES): some skins ship a variant of an ability cue under the
        // default's name plus the skin's last three digits (Worthy Spider-Man:
        // Cue_Ability_Loop_10365101_803_BP next to the default's Cue_Ability_Loop_10365101_BP).
        // No default sits at the same path, so the cue lists above skip it. Place it on the
        // default's path (re-parented when it subclasses the default).
        // RS_SUFFIX_CUES=ghost places only the form-swap ghost cues (Cloak & Dagger's 10255101 /
        // 10255201), the ones that carry the skin's own falling robe.
        let ghost_only =
            std::env::var("RS_SUFFIX_CUES").is_ok_and(|v| v.trim().eq_ignore_ascii_case("ghost"));
        // Loki's mirror preview (Cue_TraceActor_10165101_BP) has a variant per skin
        // (Cue_TraceActor_10165101_504_BP) that subclasses the default's and swaps the hologram's
        // mesh and its Materials/Mirror set: placed on the default's path like the cues above
        // (RS_MIRROR_CUE=0 turns this off).
        // Off by default. Rocket's Retro Rocketeer ships suffix cues for the device (E,
        // Cue_Summoner_Loop_10234101_002_BP: crashed the game and made it lag) and the ult
        // (Cue_Summoner_Loop_10235101_002_BP: hid the default cue's black-hole ring), so neither
        // is placed. RS_SUFFIX_CUES also takes a comma list of cue-name parts ("10234101").
        // Deadpool (1057) Moment Stealer: the weapon fire / blade cues and the diary's upgrade
        // cues only exist as suffix cues (RS_SUFFIX_CUES=0 turns this off).
        let suffix_env = std::env::var("RS_SUFFIX_CUES").ok().or_else(|| {
            target_id
                .starts_with("1057")
                .then(|| "10571102,10571103,105721,105722,105724,105725".to_string())
        });
        let suffix_parts: Vec<String> = match suffix_env.as_deref().map(str::trim) {
            Some(v)
                if !v.is_empty()
                    && !matches!(
                        v.to_ascii_lowercase().as_str(),
                        "0" | "1" | "on" | "off" | "true" | "false" | "yes" | "no" | "ghost"
                    ) =>
            {
                v.split(',')
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect()
            }
            _ => Vec::new(),
        };
        let suffix_on = if !suffix_parts.is_empty() {
            true
        } else {
            match suffix_env {
                Some(_) => feature("RS_SUFFIX_CUES", false),
                None => false,
            }
        };
        let mirror_cue = options.effects && feature("RS_MIRROR_CUE", false);
        let mut trace_placed = false;
        if suffix_on || mirror_cue {
            if let Some(skin) = cue_skin.filter(|s| *s != target_id && s.len() > 3) {
                if let (Some(own), Some(defaults)) =
                    (index.cues.get(skin), index.cues.get(target_id))
                {
                    let tag = format!("_{}_BP", &skin[skin.len() - 3..]);
                    let mut pairs: Vec<(String, String)> = own
                        .iter()
                        .filter(|(rel, _)| !defaults.contains_key(*rel))
                        .filter(|(rel, _)| {
                            (suffix_on
                                && (!ghost_only
                                    || rel.contains("_10255101_")
                                    || rel.contains("_10255201_"))
                                && (suffix_parts.is_empty()
                                    || suffix_parts.iter().any(|p| rel.contains(p.as_str()))))
                                || (mirror_cue && rel.contains("Cue_TraceActor_"))
                        })
                        .filter_map(|(rel, p)| {
                            let base = rel.strip_suffix(tag.as_str())?;
                            let target = defaults.get(&format!("{base}_BP"))?;
                            Some((p.clone(), target.clone()))
                        })
                        .collect();
                    pairs.sort();
                    let mut made: HashSet<String> = HashSet::new();
                    for (package, target) in &pairs {
                        // The class inside the package is named after the suffix cue
                        // (Cue_Ability_Loop_10257101_002_BP_C); the game loads the default's
                        // name from the default's path, so the class takes that name.
                        let inherits = place_blueprint(
                            game,
                            work_dir,
                            &content_dir,
                            package,
                            target,
                            &mut made,
                        )?;
                        if target.contains("Cue_TraceActor_") {
                            trace_placed = true;
                            // The skin's hologram mesh carries the component tag
                            // Cue_Hero_Skin_Customization_<skin>: the game shows a tagged
                            // component only for the equipped skin (always the default here), so
                            // the hologram vanished. Retag it for the default skin
                            // (RS_MIRROR_TAG=0 leaves the skin's tag).
                            // The skin's hologram mesh points at its own folder
                            // (.../<skin>/Meshes/SK_<hero>_<skin>), which never rendered here; the
                            // game's default cue uses the default skin's mesh, the very path the
                            // swap puts the skin's mesh on. Point the skin's cue there (its
                            // material list, in the skin mesh's slot order, stays).
                            // RS_MIRROR_MESH_MOVED=0 leaves the skin's path.
                            if feature("RS_MIRROR_MESH_MOVED", true) {
                                let dst = content_dir
                                    .join(target.trim_start_matches("/Game/"))
                                    .with_extension("uasset");
                                match retarget_mirror_mesh(
                                    &dst,
                                    target,
                                    &target_id[..4],
                                    skin,
                                    target_id,
                                ) {
                                    Ok(note) => log(format!("  Mirror mesh: {note} in {target}")),
                                    Err(e) => log(format!("  Mirror mesh: {target}: {e:#}")),
                                }
                            }
                            let tag_mode = std::env::var("RS_MIRROR_TAG").unwrap_or_default();
                            if !matches!(tag_mode.trim(), "0" | "off" | "false" | "no") {
                                let dst = content_dir
                                    .join(target.trim_start_matches("/Game/"))
                                    .with_extension("uasset");
                                let old_tag = format!("Cue_Hero_Skin_Customization_{skin}");
                                // Default: a neutral name nothing looks up (the game may also hide a
                                // component whose tag names the equipped skin but has no data);
                                // RS_MIRROR_TAG=default uses the default skin's tag instead.
                                let new_tag = if tag_mode.trim() == "default" {
                                    format!("Cue_Hero_Skin_Customization_{target_id}")
                                } else {
                                    "RS_NoSkinTag".to_string()
                                };
                                match names(&dst) {
                                    Ok(ns)
                                        if {
                                            for n in ns.iter().filter(|n| {
                                                n.contains("/Meshes/")
                                                    || n.starts_with("SK_")
                                                    || n.contains("Customization")
                                            }) {
                                                log(format!("  Mirror cue name: {n}"));
                                            }
                                            ns.iter().any(|n| n == &old_tag)
                                        } =>
                                    {
                                        let mut r: HashMap<String, String> = HashMap::new();
                                        r.insert(old_tag.clone(), new_tag.clone());
                                        match relocate_package(&dst, target, &r) {
                                            Ok(_) => log(format!(
                                                "  Mirror tag: {old_tag} -> {new_tag} in {target}"
                                            )),
                                            Err(e) => log(format!("  Mirror tag: {target}: {e:#}")),
                                        }
                                    }
                                    Ok(_) => log(format!(
                                        "  Mirror tag: {old_tag} not found in {target}"
                                    )),
                                    Err(e) => log(format!("  Mirror tag: {target}: {e:#}")),
                                }
                            }
                        }
                        log(format!(
                            "  Suffix cue: {package} -> {target}{}",
                            if inherits { " (re-parented)" } else { "" }
                        ));
                    }
                    if pairs.is_empty() && suffix_on {
                        log("  Suffix cue: none found".to_string());
                    }
                }
            }
        }

        // Experimental (RS_UPGRADED_FX): cues that subclass the default skin's cue are normally
        // left out (moved onto the default's path they would be their own parent). Here the
        // default cue is copied to `<name>_Base` and the skin's cue re-pointed at it. Covers
        // the skin's regular cues that inherit, and the unlockable ("upgraded") effects in
        // Slots/UpgradedSkinFX/39<skin>/, whose cues share their names with the default's;
        // those go last so they win. The Niagara systems they use stay in the game files.
        if options.effects && feature("RS_UPGRADED_FX", true) {
            let fx_skin = retexture.as_ref().map_or(source_id, |r| &r.base_skin);
            if fx_skin != target_id {
                let mut cue_bases: HashSet<String> = HashSet::new();
                // Default cue paths whose cue was re-parented above, by cue file name (lower case).
                let mut reparented: HashMap<String, Vec<String>> = HashMap::new();
                let mut done = 0;
                let fx_slot = fx_slot_name(game, &target_id[..4], fx_skin);
                let ns_swap = feature("RS_NS_SWAP", true);
                // A skin cue that drops a default system without bringing a new one in (the
                // death cue keeps the dissolve but sets its colours) can only be reproduced as a
                // subclass; the others are better served by the Niagara name swap below.
                let needs_subclass = |pkg: &str| -> bool {
                    let h = &target_id[..4];
                    let up = format!(
                        "/Game/Marvel/Characters/{h}/{fx_skin}/Slots/UpgradedSkinFX/{fx_slot}/"
                    );
                    let vfx = format!("/Game/Marvel/VFX/Particles/Characters/{h}/{target_id}/");
                    let ns = |p: &str, prefix: &str| -> HashSet<String> {
                        let Ok(file) = game.extract_package(p, &work_dir.join("scan")) else {
                            return HashSet::new();
                        };
                        names(&file)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|n| n.starts_with(prefix))
                            .filter(|n| n.rsplit('/').next().is_some_and(|f| f.starts_with("NS_")))
                            .map(|n| n[prefix.len()..].to_ascii_lowercase())
                            .collect()
                    };
                    let file = pkg.rsplit('/').next().unwrap_or(pkg);
                    let s = ns(pkg, &up);
                    // A skin cue that sets a bAbsolute* flag the default cue doesn't (Mantis
                    // Morning Dew's Cue_Scope_Loop_10207101_BP sets bAbsoluteRotation, so the
                    // ult's ground effect keeps its orientation instead of swinging with her
                    // attack animations): only a subclass carries a component property, a
                    // name swap can't. Opt-in (RS_ABS_SUBCLASS=1): on Mantis it left the ult
                    // with no ground fill and no ribbons, only a thin ring.
                    let abs_flags = |p: &str| -> HashSet<String> {
                        game.extract_package(p, &work_dir.join("scan"))
                            .ok()
                            .and_then(|f| names(&f).ok())
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|n| n.starts_with("bAbsolute"))
                            .collect()
                    };
                    let abs_skin = if feature("RS_ABS_SUBCLASS", false) {
                        abs_flags(pkg)
                    } else {
                        HashSet::new()
                    };
                    // A skin cue with no Niagara system of its own has nothing for the name swap
                    // to carry (its components or properties are what differ): only a subclass
                    // brings them (RS_NO_EMPTY_REPARENT turns this off).
                    if s.is_empty() && std::env::var_os("RS_NO_EMPTY_REPARENT").is_none() {
                        return true;
                    }
                    // Loki's unlockable cues are subclasses that override the default's Niagara
                    // component. Forcing them to be re-parented made the transformed hero's aura
                    // (Cue_Buff_10166102) disappear with Seaside Siren and changed nothing else,
                    // so it is opt-in now (RS_SUBCLASS_1016=1); the Buff cue's colour is fixed by
                    // patching IsEnemy instead (RS_BUFF_ISENEMY below).
                    if target_id.starts_with("1016") && feature("RS_SUBCLASS_1016", false) {
                        return true;
                    }
                    // Seaside Siren's / Envious Emerald's swirl round the feet of the copied hero
                    // comes from the ult's loop cue, whose skin version overrides the system's
                    // parameters and sampled bones (Characters_Position, the skeletal-mesh
                    // interfaces' bone filters); a name swap keeps the default's values and the
                    // swirl lands in the wrong place. Off by default (it changed nothing in game);
                    // RS_SUBCLASS_CUES is a comma list of cue names ("0" for none).
                    // Jubilee (1064) Snowy Sparkler: the ult wave's Christmas trees are a
                    // CueCombineNiagara system whose cue adds a fade parameter (FadingCurve) the
                    // default's cue lacks, so that cue is placed as a subclass.
                    {
                        // Vampy Jammies (1064300) lost its trees when the cue became a subclass;
                        // Snowy Sparkler (1064002) shows none either way, so no hero gets one.
                        let fallback = "0";
                        let list = std::env::var("RS_SUBCLASS_CUES")
                            .unwrap_or_else(|_| fallback.to_string());
                        if list
                            .split(',')
                            .map(str::trim)
                            .any(|c| !c.is_empty() && c != "0" && file.contains(c))
                        {
                            return true;
                        }
                    }
                    index
                        .cues
                        .get(target_id.as_str())
                        .into_iter()
                        .flatten()
                        .filter(|(rel, _)| {
                            rel.rsplit('/')
                                .next()
                                .is_some_and(|f| f.eq_ignore_ascii_case(file))
                        })
                        .any(|(_, d)| {
                            if !abs_skin.is_empty() {
                                let def_flags = abs_flags(d);
                                if abs_skin.iter().any(|f| !def_flags.contains(f)) {
                                    return true;
                                }
                            }
                            let dn = ns(d, &vfx);
                            if dn.iter().any(|r| !s.contains(r)) && s.iter().all(|r| dn.contains(r))
                            {
                                return true;
                            }
                            // The default cue has no system at all and the skin's brings one
                            // (Magik's Cue_Ability_Loop_10298101_BP, the ult's state cue: the skin's
                            // adds NS_102981_MoveLoop_01, the magic circle under her, and points its
                            // AudioID at the upgraded row 10298102, the ult music): nothing for the
                            // name swap to pair, only a subclass carries both
                            // (RS_EMPTY_DEFAULT_SUBCLASS=0 turns this off).
                            if dn.is_empty()
                                && !s.is_empty()
                                && feature("RS_EMPTY_DEFAULT_SUBCLASS", true)
                            {
                                return true;
                            }
                            // The skin brings new system(s) but the default cue has more
                            // systems than the skin has new ones (Luna Snow's ult: the default
                            // has Activation_01 + Loop_03, the skin only Floot_01 for the
                            // floor). The name swap needs equal counts to pair them; the
                            // skin's cue overrides one component of the default cue, so as a
                            // subclass it reproduces exactly that. Opt-in (RS_UNPAIRED_SUBCLASS=1): in
                            // Luna Snow's case the subclass made the whole cue disappear (no
                            // floor, and the default's bars gone too); the name swap below
                            // pairs the system the skin brings with the default's NS_Loop.
                            if !feature("RS_UNPAIRED_SUBCLASS", false) {
                                return false;
                            }
                            let s_only = s.iter().filter(|r| !dn.contains(*r)).count();
                            let d_only = dn.iter().filter(|r| !s.contains(*r)).count();
                            s_only > 0 && d_only > s_only
                        })
                };
                for (package, target) in
                    inheriting_cues(game, &work_dir.join("cues"), fx_skin, target_id)
                        .into_iter()
                        .filter(|_| !ns_swap)
                {
                    place_cue(
                        game,
                        work_dir,
                        &content_dir,
                        &package,
                        &target,
                        &mut cue_bases,
                    )?;
                    log(format!("  Inheriting cue: {package} -> {target}"));
                    done += 1;
                }
                let hero = &target_id[..4];
                let from = format!(
                    "/Game/Marvel/Characters/{hero}/{fx_skin}/Slots/UpgradedSkinFX/{fx_slot}/"
                );
                let mut by_name: HashMap<String, Vec<&String>> = HashMap::new();
                for (rel, pkg) in index.cues.get(target_id).into_iter().flatten() {
                    let file = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
                    by_name.entry(file).or_default().push(pkg);
                }
                let mut fx = game.packages_under(&from);
                fx.sort();
                let mut upgraded = 0;
                for package in &fx {
                    let file_name = package.rsplit('/').next().unwrap_or(package);
                    if !file_name.starts_with("Cue_") {
                        continue;
                    }
                    // A cue that subclasses the default cue of the MarvelGAS plugin
                    // (/MarvelGAS/.../Cues/101595/...) has no default under /Game/, so neither
                    // the by-name match nor the NS swap sees it and the default effect plays.
                    // Place it over the plugin's cue, like the cues of /Game/. Opt-in
                    // (RS_GAS_CUES=1): in the current game build a mod package at a /MarvelGAS/
                    // path, even an unchanged copy of the game's own cue, makes the whole ability
                    // lose its effects.
                    if feature("RS_GAS_CUES", false) {
                        let parent = game
                            .extract_package(package, &work_dir.join("extract"))
                            .ok()
                            .and_then(|f| names(&f).ok())
                            .and_then(|ns| {
                                ns.into_iter().find(|n| {
                                    n.starts_with("/MarvelGAS/")
                                        && n.contains(&format!("/{target_id}/"))
                                        && n.rsplit('/').next() == Some(file_name)
                                })
                            });
                        if let Some(parent) = parent {
                            match place_cue(
                                game,
                                work_dir,
                                &content_dir,
                                package,
                                &parent,
                                &mut cue_bases,
                            ) {
                                Ok(inherits) => {
                                    log(format!(
                                        "  Upgraded FX: {file_name} -> {parent}{}",
                                        if inherits {
                                            " (re-parented, MarvelGAS)"
                                        } else {
                                            ""
                                        }
                                    ));
                                    upgraded += 1;
                                    continue;
                                }
                                Err(e) => log(format!(
                                    "  Upgraded FX: {file_name}: MarvelGAS cue left as is: {e:#}"
                                )),
                            }
                        }
                    }
                    // An unlockable cue with no namesake among the default's cues that subclasses
                    // one of them under another name (Cloak & Dagger's Cue_Scope_Loop_10257103_BP,
                    // a subclass of the default's ..._10257102_BP that draws the ult's crystal
                    // floor): the name swap can't pair it, so it takes over its parent's path,
                    // the class renamed to the parent's. Opt-in (RS_PARENT_CUE=1): in Cloak & Dagger's case the
                    // game kept the parent's own system; the NS pairing above handles it instead.
                    if feature("RS_PARENT_CUE", false)
                        && !by_name.contains_key(&file_name.to_ascii_lowercase())
                    {
                        let defaults: HashSet<String> =
                            by_name.values().flatten().map(|s| (*s).clone()).collect();
                        let parent = game
                            .extract_package(package, &work_dir.join("extract"))
                            .ok()
                            .and_then(|f| names(&f).ok())
                            .and_then(|ns| ns.into_iter().find(|n| defaults.contains(n)));
                        if let Some(parent) = parent {
                            match place_blueprint(
                                game,
                                work_dir,
                                &content_dir,
                                package,
                                &parent,
                                &mut cue_bases,
                            ) {
                                Ok(_) => {
                                    log(format!(
                                        "  Upgraded FX: {file_name} -> {parent} (re-parented, renamed)"
                                    ));
                                    upgraded += 1;
                                    continue;
                                }
                                Err(e) => log(format!(
                                    "  Upgraded FX: {file_name}: parent cue left as is: {e:#}"
                                )),
                            }
                        }
                    }
                    // Ultron's ult drones (Cue_Summoner_Loop_10288101_BP) and Magik's demon
                    // (Cue_Summoner_Loop_10296201_BP, shift + M2 of the demon form): the unlockable version
                    // carries a 10-slot mesh that the game's summon animation doesn't draw (no
                    // robots) and, through the same package, loses the skin's hit effect colour.
                    // The default's own cue plus the skin's mesh moved to the default's path
                    // renders the drones and the purple effects correctly.
                    if (hero == "1028" || hero == "1029") && file_name.contains("Summoner_Loop") {
                        log(format!(
                            "  Upgraded FX: {file_name} left as the default's own cue"
                        ));
                        continue;
                    }
                    // Diagnostic (RS_UPGRADED_SKIP=Summoner_Loop_10288101,...): leave the default's
                    // own version of the cues whose file name contains one of these words.
                    // Coastal Couple (1025305): re-parenting Cue_Scope_Loop_10257101_BP or copying
                    // Cue_Ability_Loop_10257102_BP makes the game exit silently at hero select; the
                    // skin's effects (water spiral, dolphins, trails) come from the other cues.
                    // Black Widow (1033, Frostbite Fairy 1033003 and Aquatic Assassin 1033504 tested): the skin's
                    // weapon cue, re-parented, leaves the weapons floating or exits the game silently (its mesh components lose their link to the default's); the
                    // default cue stays and the skin's rifle MIs are copied onto the ones it names.
                    let default_skip = if package.contains("/391025305/") {
                        "Scope_Loop_10257101,Ability_Loop_10257102".to_string()
                    } else if package.contains("/391033") {
                        "Cue_Weapon_Loop_103312".to_string()
                    } else {
                        String::new()
                    };
                    if let Ok(skip) = std::env::var("RS_UPGRADED_SKIP")
                        .or_else(|_| Ok::<_, std::env::VarError>(default_skip))
                    {
                        let lower = file_name.to_ascii_lowercase();
                        if skip
                            .split(',')
                            .map(|w| w.trim().to_ascii_lowercase())
                            .any(|w| !w.is_empty() && lower.contains(&w))
                        {
                            log(format!(
                                "  Upgraded FX: {file_name} skipped (RS_UPGRADED_SKIP)"
                            ));
                            continue;
                        }
                    }
                    // With RS_NS_SWAP only the cues a name swap can't reproduce are placed as
                    // subclasses; the rest are handled by the swap below.
                    if ns_swap && !needs_subclass(package) {
                        log(format!("  Upgraded FX: {file_name} left to the NS swap"));
                        continue;
                    }
                    let Some(targets) = by_name.get(&file_name.to_ascii_lowercase()) else {
                        log(format!("  Upgraded FX: no default cue named {file_name}"));
                        continue;
                    };
                    for target in targets {
                        if name_collides(game, work_dir, package, target)? {
                            log(format!(
                                "  Upgraded FX: {file_name} left as is (its name would collide with the parent's)"
                            ));
                            continue;
                        }
                        let inherits = place_cue(
                            game,
                            work_dir,
                            &content_dir,
                            package,
                            target,
                            &mut cue_bases,
                        )?;
                        log(format!(
                            "  Upgraded FX: {file_name} -> {target}{}",
                            if inherits { " (re-parented)" } else { "" }
                        ));
                        if inherits {
                            reparented
                                .entry(file_name.to_ascii_lowercase())
                                .or_default()
                                .push(target.to_string());
                        }
                        upgraded += 1;
                    }
                }
                log(format!(
                    "  Cue extras: {done} inheriting cue(s), {upgraded} upgraded cue(s) ({} packages in {fx_slot})",
                    fx.len()
                ));
                // Also the whole folder under the default's own id, in case the game builds
                // these paths from the equipped skin id.
                let to = format!(
                    "/Game/Marvel/Characters/{hero}/{target_id}/Slots/UpgradedSkinFX/39{target_id}/"
                );
                for package in &fx {
                    let target = format!("{to}{}", &package[from.len()..]);
                    let file = game.extract_package(package, &work_dir.join("extract"))?;
                    let dst = stage(&file, &content_dir, &target)?;
                    // A cue that was re-parented sits at the default's path, so its parent there
                    // is now the skin's own cue (a second copy of the same components); this
                    // copy goes back to the original parent, kept as `<default>_Base`, as in the
                    // real skin (RS_FX_FOLDER_BASE=0 turns this off).
                    let mut renames = HashMap::new();
                    if feature("RS_FX_FOLDER_BASE", true) {
                        let leaf = package
                            .rsplit('/')
                            .next()
                            .unwrap_or(package)
                            .to_ascii_lowercase();
                        for t in reparented.get(&leaf).into_iter().flatten() {
                            renames.insert(t.clone(), format!("{t}_Base"));
                        }
                        if !renames.is_empty() {
                            log(format!(
                                "  Upgraded FX folder: {leaf} inherits from the original default cue"
                            ));
                        }
                    }
                    relocate_package(&dst, &target, &renames)?;
                }
                log(format!(
                    "  Upgraded FX folder: {} packages copied to 39{target_id}",
                    fx.len()
                ));
            }
        }

        // Experimental (RS_SKIN_CUSTOM): a skin's customization cues
        // (Slots/SkinCustomizations/45<skin>/Cue_Hero_Skin_Customization_<skin>[_Lobby]) carry
        // the tag GameplayCue.HeroSkinCustomization.45<skin>0000, which the game looks up with
        // the equipped skin's id. The default skin has none: copy them to the default's id
        // and rename the tag to match.
        if options.effects && std::env::var_os("RS_SKIN_CUSTOM").is_some() {
            let fx_skin = retexture.as_ref().map_or(source_id, |r| &r.base_skin);
            if fx_skin != target_id {
                let hero = &target_id[..4];
                let from = format!(
                    "/Game/Marvel/Characters/{hero}/{fx_skin}/Slots/SkinCustomizations/45{fx_skin}/"
                );
                let to = format!(
                    "/Game/Marvel/Characters/{hero}/{target_id}/Slots/SkinCustomizations/45{target_id}/"
                );
                let (tag_old, tag_new) = (format!("45{fx_skin}"), format!("45{target_id}"));
                let mut pk = game.packages_under(&from);
                pk.sort();
                for package in &pk {
                    let rest = package[from.len()..].replace(fx_skin.as_str(), target_id.as_str());
                    let target = format!("{to}{rest}");
                    let file = game.extract_package(package, &work_dir.join("extract"))?;
                    let renames: HashMap<String, String> = names(&file)?
                        .into_iter()
                        .filter(|n| {
                            n.starts_with("GameplayCue.HeroSkinCustomization.")
                                && n.contains(&tag_old)
                        })
                        .map(|n| {
                            let new = n.replace(&tag_old, &tag_new);
                            (n, new)
                        })
                        .collect();
                    let dst = stage(&file, &content_dir, &target)?;
                    relocate_package(&dst, &target, &renames)?;
                    log(format!(
                        "  Skin customization: {package} -> {target} ({} tag name(s) renamed)",
                        renames.len()
                    ));
                }
            }
        }

        // Diagnostic (RS_SKIN_LIST): every package of the game that carries the skin id (or
        // the default id) in its path outside Meshes/Textures/Materials, plus the packages of
        // the default's VFX folders for the ult ability (the first five digits of the folder).
        if std::env::var_os("RS_SKIN_LIST").is_some() {
            let fx_skin = retexture
                .as_ref()
                .map_or(source_id, |r| &r.base_skin)
                .to_string();
            let hero = &target_id[..4];
            let mut all = game.packages_under("/Game/Marvel/");
            all.sort();
            let noisy = [
                "/Meshes/",
                "/Textures/",
                "/Materials/",
                "/Mesh/",
                "/Sound/",
                "/Audio/",
            ];
            let mine: Vec<&String> = all
                .iter()
                .filter(|p| {
                    p.contains(&format!("/{fx_skin}/")) || p.contains(&format!("_{fx_skin}"))
                })
                .filter(|p| !noisy.iter().any(|n| p.contains(n)))
                .collect();
            log(format!(
                "  Skin list: {} package(s) mention {fx_skin}",
                mine.len()
            ));
            for p in mine.iter().take(400) {
                log(format!("  Skin list: {p}"));
            }
            let dvfx = format!("/Game/Marvel/VFX/Particles/Characters/{hero}/{target_id}/");
            let dpk: Vec<&String> = all.iter().filter(|p| p.starts_with(&dvfx)).collect();
            log(format!(
                "  Skin list: {} package(s) in the default VFX folder",
                dpk.len()
            ));
            for p in dpk.iter().take(400) {
                log(format!("  Skin list default: {p}"));
            }
            let others: std::collections::BTreeSet<&str> = all
                .iter()
                .filter_map(|p| {
                    p.strip_prefix(&format!("/Game/Marvel/VFX/Particles/Characters/{hero}/"))
                })
                .filter_map(|p| p.split('/').next())
                .collect();
            log(format!(
                "  Skin list: VFX folders of hero {hero}: {others:?}"
            ));
        }

        // Diagnostic (RS_FX_SCAN): which assets of the hero mention the upgraded-FX folders.
        if std::env::var_os("RS_FX_SCAN").is_some() {
            use rayon::prelude::*;
            let fx_skin = retexture.as_ref().map_or(source_id, |r| &r.base_skin);
            let hero = &target_id[..4];
            let own = format!("/Game/Marvel/Characters/{hero}/{fx_skin}/Slots/SkinCustomizations/");
            for p in game.packages_under(&own) {
                log(format!("  FX scan: skin customization asset {p}"));
            }
            let prefix = format!("/Game/Marvel/Characters/{hero}/");
            let mut hits: Vec<(String, String)> = game
                .packages_under(&prefix)
                .par_iter()
                .filter(|p| !p.contains("/Slots/UpgradedSkinFX/"))
                .filter(|p| {
                    let seg = p[prefix.len()..].split('/').next().unwrap_or("");
                    seg == target_id
                        || seg == fx_skin
                        || !(seg.len() == 7 && seg.bytes().all(|b| b.is_ascii_digit()))
                })
                .filter_map(|p| {
                    let n = game.header_names(p).ok()?;
                    let h = n.into_iter().find(|n| {
                        let l = n.to_ascii_lowercase();
                        l.contains("upgradedskin") || l.contains("skincustomization")
                    })?;
                    Some((p.clone(), h))
                })
                .collect();
            hits.sort();
            log(format!(
                "  FX scan: {} package(s) mention upgraded FX",
                hits.len()
            ));
            for (p, h) in hits.iter().take(40) {
                log(format!("  FX scan: {p} -> {h}"));
            }

            // Every name that mentions upgraded FX / skin customization in those packages
            // (the line above only shows the first one).
            for (p, _) in hits.iter().take(12) {
                let mut v: Vec<String> = game
                    .header_names(p)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|n| {
                        let l = n.to_ascii_lowercase();
                        l.contains("upgradedskin") || l.contains("skincustomization")
                    })
                    .collect();
                v.sort();
                v.dedup();
                for n in v.iter().take(30) {
                    log(format!("  FX scan all: {p} -> {n}"));
                }
            }

            // Every UpgradedSkinFX folder of the hero, per skin, with package counts: shows
            // whether the game now keys upgraded FX by something other than 39<skin id>.
            {
                let mut dirs: std::collections::BTreeMap<String, usize> = Default::default();
                let marker = "/Slots/UpgradedSkinFX/";
                for p in game.packages_under(&prefix) {
                    if let Some(i) = p.find(marker) {
                        let folder = p[i + marker.len()..].split('/').next().unwrap_or("");
                        let skin = p[prefix.len()..].split('/').next().unwrap_or("");
                        *dirs.entry(format!("{skin} / {folder}")).or_default() += 1;
                    }
                }
                log(format!(
                    "  FX scan: {} UpgradedSkinFX folder(s) in hero {hero}",
                    dirs.len()
                ));
                for (k, c) in &dirs {
                    log(format!("  FX scan folder: {k} ({c} package(s))"));
                }
            }

            // Who refers to the hero's animation montages (blueprints, tables, cues)? If the
            // game reaches the ult montage through another package, that is the one to swap.
            {
                use rayon::prelude::*;
                let mut refs: Vec<(String, Vec<String>)> = game
                    .packages_under(&prefix)
                    .par_iter()
                    .filter(|p| {
                        !p.contains("/Animations/")
                            && !p.contains("/Slots/UpgradedSkinFX/")
                            && (p.contains("ChildBP")
                                || p.contains("/Cues/")
                                || p.contains("Table")
                                || p.contains("ABP")
                                || p.contains("AnimBP")
                                || p.contains("Data"))
                    })
                    .filter_map(|p| {
                        let mut v: Vec<String> = game
                            .header_names(p)
                            .ok()?
                            .into_iter()
                            .filter(|n| n.contains("/Animations/") && !n.contains("/Camera/"))
                            .collect();
                        v.sort();
                        v.dedup();
                        if v.is_empty() {
                            None
                        } else {
                            Some((p.clone(), v))
                        }
                    })
                    .collect();
                refs.sort();
                log(format!(
                    "  FX scan: {} package(s) outside Animations/ name animations",
                    refs.len()
                ));
                for (p, v) in refs.iter().take(80) {
                    log(format!(
                        "  FX scan anim-ref: {p} -> {:?}",
                        &v[..v.len().min(8)]
                    ));
                }
            }

            for (label, m) in [
                (fx_skin.as_str(), index.cues.get(fx_skin.as_str())),
                (target_id.as_str(), index.cues.get(target_id.as_str())),
            ] {
                let mut v: Vec<&String> = m.into_iter().flat_map(|m| m.keys()).collect();
                v.sort();
                log(format!(
                    "  FX scan: {label} has {} cue(s) under Cues/",
                    v.len()
                ));
                for k in v.iter().take(80) {
                    log(format!("  FX scan cue {label}: {k}"));
                }
            }

            // Niagara systems named by each upgraded cue and by the default cue it replaces.
            {
                let mut by_name: HashMap<String, Vec<&String>> = HashMap::new();
                for (rel, pkg) in index.cues.get(target_id.as_str()).into_iter().flatten() {
                    let f = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
                    by_name.entry(f).or_default().push(pkg);
                }
                let from = format!(
                    "/Game/Marvel/Characters/{hero}/{fx_skin}/Slots/UpgradedSkinFX/{}/",
                    fx_slot_name(game, hero, fx_skin)
                );
                let ns_names = |pkg: &str| -> Vec<String> {
                    let Ok(file) = game.extract_package(pkg, &work_dir.join("scan")) else {
                        return vec![];
                    };
                    let mut v: Vec<String> = names(&file)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|n| n.contains("/NS_") || n.contains("/Particles/"))
                        .collect();
                    v.sort();
                    v
                };
                let mut fx = game.packages_under(&from);
                fx.sort();
                for package in fx
                    .iter()
                    .filter(|p| p.rsplit('/').next().is_some_and(|f| f.starts_with("Cue_")))
                {
                    let file_name = package.rsplit('/').next().unwrap_or(package);
                    log(format!("  FX scan cue {file_name}:"));
                    for n in ns_names(package).iter().take(14) {
                        log(format!("      skin    uses {n}"));
                    }
                    for def in by_name
                        .get(&file_name.to_ascii_lowercase())
                        .into_iter()
                        .flatten()
                    {
                        log(format!("      default {def}"));
                        for n in ns_names(def).iter().take(14) {
                            log(format!("      default uses {n}"));
                        }
                    }
                }
            }

            // Hero-level packages (outside every skin folder) that name this skin's own folder:
            // the places that could hold a per-skin effect map the animation overrides miss.
            let own_dir = format!("/{fx_skin}/");
            let scanned: Vec<String> = game
                .packages_under(&prefix)
                .into_iter()
                .filter(|p| {
                    let seg = p[prefix.len()..].split('/').next().unwrap_or("");
                    !(seg.len() == 7 && seg.bytes().all(|b| b.is_ascii_digit()))
                })
                .collect();
            let mut refs: Vec<(String, String)> = scanned
                .par_iter()
                .filter_map(|p| {
                    let n = game.header_names(p).ok()?;
                    let h = n.into_iter().find(|n| n.contains(&own_dir))?;
                    Some((p.clone(), h))
                })
                .collect();
            refs.sort();
            log(format!(
                "  FX scan: {} of {} hero-level package(s) name {fx_skin}'s folder",
                refs.len(),
                scanned.len()
            ));
            for (p, h) in refs.iter().take(60) {
                log(format!("  FX scan ref: {p} -> {h}"));
            }

            // Packages inside the skin's own folder (not UpgradedSkinFX) that name a Niagara
            // system: shows who spawns skin-only effects such as NS_<skin>_Glow_*.
            let skin_dir = format!("/Game/Marvel/Characters/{hero}/{fx_skin}/");
            let mut own_ns: Vec<(String, Vec<String>)> = game
                .packages_under(&skin_dir)
                .par_iter()
                .filter(|p| !p.contains("/Slots/UpgradedSkinFX/"))
                .filter_map(|p| {
                    let mut v: Vec<String> = game
                        .header_names(p)
                        .ok()?
                        .into_iter()
                        .filter(|n| n.contains("/VFX/Particles/"))
                        .collect();
                    v.sort();
                    v.dedup();
                    if v.is_empty() {
                        None
                    } else {
                        Some((p.clone(), v))
                    }
                })
                .collect();
            own_ns.sort();
            log(format!(
                "  FX scan: {} skin package(s) name Niagara systems",
                own_ns.len()
            ));
            for (p, v) in own_ns.iter().take(100) {
                log(format!("  FX scan own: {p} -> {v:?}"));
            }

            // Everything the RS_OVERLAY mods ship: those packages are read from the mod, not
            // from the game, whenever the swap extracts them.
            if game.overlay_count() > 0 {
                let mut ov: Vec<String> = game
                    .packages_under("/Game/")
                    .into_iter()
                    .filter(|p| game.from_overlay(p))
                    .collect();
                ov.sort();
                log(format!(
                    "  FX scan: overlay mods supply {} package(s)",
                    ov.len()
                ));
                for p in ov.iter().take(400) {
                    log(format!("  FX scan overlay: {p}"));
                }
            }
        }

        // Default-skin animations name per-skin overrides (effects, sounds and
        // materials in anim notifies): the default entry takes the skin's asset.
        let override_skin = retexture.as_ref().map_or(source_id, |r| &r.base_skin);
        let overrides = skin_overrides(
            game,
            &work_dir.join("overrides"),
            override_skin,
            target_id,
            options,
        );
        let overrides: Vec<_> = overrides
            .into_iter()
            .filter(|(p, _)| {
                !content_dir
                    .join(p.trim_start_matches("/Game/"))
                    .with_extension("uasset")
                    .exists()
            })
            .filter(|(p, _)| !(p.contains("/Animations/Emotes/") && !p.contains("Lobby")))
            // Diagnostic: RS_NO_OVERRIDES=1 leaves the default's animations alone.
            .filter(|_| !feature("RS_NO_OVERRIDES", false))
            .collect();
        for (package, renames) in &overrides {
            log(format!("    override: {package}"));
            let file = game.extract_package(package, &work_dir.join("extract"))?;
            let dst = stage(&file, &content_dir, package)?;
            relocate_package(&dst, package, renames)?;
        }
        if !overrides.is_empty() {
            log(format!(
                "  Animation overrides: {} packages",
                overrides.len()
            ));
        }

        // Experimental (RS_NS_SWAP): the default skin's cues and animations name its Niagara
        // systems and other effect assets (VFX/Particles/Characters/<hero>/<default>/<rel>).
        // The skin ships assets with the same relative path either in its unlockable effects
        // (Slots/UpgradedSkinFX/39<skin>/<rel>, Niagara only) or in its own effects folder
        // (VFX/Particles/Characters/<hero>/<skin>/<rel>). Point the default packages at the
        // skin's assets (same name-table swap the animation overrides use). Runs after the
        // overrides, on top of any package they already staged.
        if options.effects && feature("RS_NS_SWAP", true) {
            use rayon::prelude::*;
            let fx_skin = retexture.as_ref().map_or(source_id, |r| &r.base_skin);
            if fx_skin != target_id {
                let hero = &target_id[..4];
                let up = format!(
                    "/Game/Marvel/Characters/{hero}/{fx_skin}/Slots/UpgradedSkinFX/{}/",
                    fx_slot_name(game, hero, fx_skin)
                );
                let vfx = format!("/Game/Marvel/VFX/Particles/Characters/{hero}/{target_id}/");
                let own_vfx = format!("/Game/Marvel/VFX/Particles/Characters/{hero}/{fx_skin}/");
                let mut swaps: HashMap<String, String> = game
                    .packages_under(&up)
                    .into_iter()
                    .filter(|p| p.rsplit('/').next().is_some_and(|f| f.starts_with("NS_")))
                    .map(|p| (p[up.len()..].to_ascii_lowercase(), p))
                    .collect();
                let upgraded = swaps.len();
                // Some skins name their unlockable systems after the slot (NS_3910480002_Attack_01)
                // rather than the ability (NS_104861_Attack_01): pair those with the default's
                // by what follows the id (one edit of slack: Start_01 / Satart_01).
                {
                    let leaf = |r: &str| r.rsplit('/').next().unwrap_or(r).to_string();
                    let tail = |r: &str| -> String {
                        let l = leaf(r);
                        let l = l.strip_prefix("ns_").unwrap_or(&l).to_string();
                        match l.split_once('_') {
                            Some((a, rest))
                                if !a.is_empty() && a.chars().all(|c| c.is_ascii_digit()) =>
                            {
                                rest.to_string()
                            }
                            _ => l,
                        }
                    };
                    let dir = |r: &str| {
                        r.rsplit_once('/')
                            .map_or(String::new(), |(d, _)| d.to_string())
                    };
                    let defaults: Vec<String> = game
                        .packages_under(&vfx)
                        .into_iter()
                        .map(|p| p[vfx.len()..].to_ascii_lowercase())
                        .filter(|r| leaf(r).starts_with("ns_"))
                        .collect();
                    let default_set: HashSet<&String> = defaults.iter().collect();
                    let unnamed: Vec<(String, String)> = swaps
                        .iter()
                        .filter(|(r, _)| !default_set.contains(r))
                        .map(|(r, p)| (r.clone(), p.clone()))
                        .collect();
                    let mut taken: HashSet<String> = HashSet::new();
                    let mut added: Vec<(String, String, String)> = vec![];
                    for pass in 0..2 {
                        for (rel, pkg) in &unnamed {
                            if added.iter().any(|(s, _, _)| s == rel) {
                                continue;
                            }
                            let (d, t) = (dir(rel), tail(rel));
                            let found: Vec<&String> = defaults
                                .iter()
                                .filter(|x| {
                                    let x: &String = x;
                                    dir(x) == d && !taken.contains(x) && !swaps.contains_key(x)
                                })
                                .filter(|x| {
                                    let xt = tail(x);
                                    if pass == 0 {
                                        xt == t
                                    } else {
                                        within_one_edit(&xt, &t)
                                    }
                                })
                                .collect();
                            if let [one] = found.as_slice() {
                                taken.insert((*one).clone());
                                added.push((rel.clone(), (*one).clone(), pkg.clone()));
                            }
                        }
                    }
                    // The same name under another ability's folder (NS_105401_Phoenix_04 in the
                    // default, NS_105471_Phoenix_04 in the skin's unlockable set): pair it when it
                    // is the only one of that name on either side.
                    {
                        let own_rels: HashSet<String> = game
                            .packages_under(&own_vfx)
                            .into_iter()
                            .map(|p| p[own_vfx.len()..].to_ascii_lowercase())
                            .collect();
                        let still: Vec<&(String, String)> = unnamed
                            .iter()
                            .filter(|(r, _)| leaf(r).starts_with("ns_"))
                            .filter(|(r, _)| !added.iter().any(|(s, _, _)| s == r))
                            .collect();
                        for (rel, pkg) in &still {
                            let t = tail(rel);
                            if still.iter().filter(|(r, _)| tail(r) == t).count() != 1 {
                                continue;
                            }
                            let found: Vec<&String> = defaults
                                .iter()
                                .filter(|x| {
                                    let x: &String = x;
                                    tail(x) == t
                                        && !taken.contains(x)
                                        && !swaps.contains_key(x)
                                        && !own_rels.contains(x)
                                })
                                .collect();
                            if let [one] = found.as_slice() {
                                taken.insert((*one).clone());
                                added.push((rel.clone(), (*one).clone(), pkg.clone()));
                            }
                        }
                    }
                    // With the rest paired, a single system left on each side of a folder is the
                    // same effect under another name (Fire_01 / Range_01, the ult's floor).
                    if added.len() >= 3 {
                        let left_s: Vec<&(String, String)> = unnamed
                            .iter()
                            .filter(|(r, _)| leaf(r).starts_with("ns_"))
                            .filter(|(r, _)| !added.iter().any(|(s, _, _)| s == r))
                            .collect();
                        log(format!(
                            "  NS leftovers: {} skin-only {:?}",
                            left_s.len(),
                            left_s.iter().map(|(r, _)| r.as_str()).collect::<Vec<_>>()
                        ));
                        if let [s] = left_s.as_slice() {
                            let folder = dir(&s.0);
                            let left_d: Vec<&String> = defaults
                                .iter()
                                .filter(|x| {
                                    let x: &String = x;
                                    dir(x) == folder && !swaps.contains_key(x) && !taken.contains(x)
                                })
                                .collect();
                            log(format!("  NS leftovers: default-only {left_d:?}"));
                            if let [d] = left_d.as_slice() {
                                added.push((s.0.clone(), (*d).clone(), s.1.clone()));
                            }
                        }
                    }
                    for (skin_rel, def_rel, pkg) in added {
                        log(format!("  NS name pair: {def_rel} -> {skin_rel}"));
                        swaps.insert(def_rel, pkg);
                    }
                }
                for p in game.packages_under(&own_vfx) {
                    swaps
                        .entry(p[own_vfx.len()..].to_ascii_lowercase())
                        .or_insert(p);
                }
                // Some skins only ship the unlockable effects of one form (Magik Amethyst Abyss:
                // the demon form's teleport 102942), and the real skin plays them in the other
                // form as well, where the default's own versions stay (orange rings and
                // sphere instead of blue). The default's effect of the other form takes the
                // skin's one (RS_FORM_ALIAS=0 turns this off). The demon form's spin
                // (NS_102952_Attack_03) is a much bigger sphere than the base form's slash, so
                // the base spin keeps the default's own effect.
                if feature("RS_FORM_ALIAS", true) {
                    let alias: &[(&str, &str)] = if hero == "1029" {
                        &[
                            ("102941/ns_102941_release_01", "102942/ns_102942_release_03"),
                            (
                                "102941/ns_102941_sendloop_01",
                                "102942/ns_102942_sendloop_03",
                            ),
                            ("102941/ns_102941_end_01", "102942/ns_102942_release_03"),
                        ]
                    } else {
                        &[]
                    };
                    for (def_rel, skin_rel) in alias {
                        if swaps.contains_key(*def_rel) {
                            continue;
                        }
                        if let Some(pkg) = swaps.get(*skin_rel).cloned() {
                            log(format!("  NS form alias: {def_rel} -> {skin_rel}"));
                            swaps.insert((*def_rel).to_string(), pkg);
                        }
                    }
                }
                // Diagnostic (RS_NS_SKIP=range_02,release_02): keep the default skin's version
                // of the Niagara systems whose path contains one of these words, to tell which
                // system draws which part of an ultimate.
                if let Ok(skip) = std::env::var("RS_NS_SKIP") {
                    for word in skip.split(',') {
                        let word = word.trim().to_ascii_lowercase();
                        if word.is_empty() {
                            continue;
                        }
                        let before = swaps.len();
                        swaps.retain(|rel, _| !rel.contains(&word));
                        log(format!(
                            "  RS_NS_SKIP {word}: {} swap(s) dropped",
                            before - swaps.len()
                        ));
                    }
                }
                // Cues whose skin version uses differently named systems than the default
                // one (Trajectory_01 for Trajectory_03): when the same number is left over on
                // each side, pair them in order.
                let mut extra: HashMap<String, HashMap<String, String>> = HashMap::new();
                {
                    let mut by_name: HashMap<String, Vec<&String>> = HashMap::new();
                    for (rel, pkg) in index.cues.get(target_id.as_str()).into_iter().flatten() {
                        let f = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
                        by_name.entry(f).or_default().push(pkg);
                    }
                    let ns_of = |pkg: &str, prefix: &str| -> Vec<String> {
                        let Ok(file) = game.extract_package(pkg, &work_dir.join("scan")) else {
                            return vec![];
                        };
                        let mut v: Vec<String> = names(&file)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|n| n.starts_with(prefix))
                            .filter(|n| n.rsplit('/').next().is_some_and(|f| f.starts_with("NS_")))
                            .collect();
                        v.sort();
                        v.dedup();
                        v
                    };
                    for package in game.packages_under(&up) {
                        let file_name = package.rsplit('/').next().unwrap_or(&package).to_string();
                        if !file_name.starts_with("Cue_") {
                            continue;
                        }
                        let skin_ns = ns_of(&package, &up);
                        let mut defs: Vec<&String> = by_name
                            .get(&file_name.to_ascii_lowercase())
                            .into_iter()
                            .flatten()
                            .copied()
                            .collect();
                        // A cue with no namesake that subclasses one of the default's cues under
                        // another name (Cloak & Dagger's Cue_Scope_Loop_10257103_BP, the ult's
                        // floor, a subclass of the default's ..._10257102_BP) is paired with that
                        // parent: its system replaces the one the parent names.
                        if defs.is_empty() && feature("RS_PARENT_CUE_PAIR", true) {
                            let skin_names = game
                                .extract_package(&package, &work_dir.join("scan"))
                                .ok()
                                .and_then(|f| names(&f).ok())
                                .unwrap_or_default();
                            if let Some(parent) = index
                                .cues
                                .get(target_id.as_str())
                                .into_iter()
                                .flatten()
                                .map(|(_, p)| p)
                                .find(|p| skin_names.iter().any(|n| n == *p))
                            {
                                log(format!(
                                    "  NS pair: {file_name} pairs with its parent {parent}"
                                ));
                                defs.push(parent);
                            }
                        }
                        for def in defs {
                            let def_ns = ns_of(def, &vfx);
                            let rel_s = |n: &str| n[up.len()..].to_ascii_lowercase();
                            let rel_d = |n: &str| n[vfx.len()..].to_ascii_lowercase();
                            let (s_set, d_set): (HashSet<String>, HashSet<String>) = (
                                skin_ns.iter().map(|n| rel_s(n)).collect(),
                                def_ns.iter().map(|n| rel_d(n)).collect(),
                            );
                            let s_only: Vec<&String> = skin_ns
                                .iter()
                                .filter(|n| !d_set.contains(&rel_s(n)))
                                .collect();
                            let d_only: Vec<&String> = def_ns
                                .iter()
                                .filter(|n| !s_set.contains(&rel_d(n)))
                                .collect();
                            if feature("RS_NS_PAIR", true)
                                && !s_only.is_empty()
                                && s_only.len() == d_only.len()
                                && s_only.len() <= 3
                            {
                                for (d, s) in d_only.iter().zip(&s_only) {
                                    log(format!("  NS pair: {file_name}: {d} -> {s}"));
                                    let m = extra.entry((*def).clone()).or_default();
                                    m.insert((*d).clone(), (*s).clone());
                                    // The import's object name is its own name-map entry
                                    // ("NS_103851_Trajectory_03"): it has to name the skin's
                                    // system too, or the asset loads as nothing.
                                    let (dn, sn) = (
                                        d.rsplit('/').next().unwrap_or(d.as_str()),
                                        s.rsplit('/').next().unwrap_or(s.as_str()),
                                    );
                                    if dn != sn {
                                        m.insert(dn.to_string(), sn.to_string());
                                    }
                                }
                            } else if feature("RS_UNPAIRED_PAIR", true)
                                && s_only.len() == 1
                                && d_only.len() > 1
                                && d_only
                                    .iter()
                                    .filter(|n| {
                                        n.rsplit('/').next().is_some_and(|f| {
                                            f.to_ascii_lowercase().contains("loop")
                                        })
                                    })
                                    .count()
                                    == 1
                            {
                                // The skin brings one system where the default cue has several
                                // (Luna Snow's ult: Activation_01 + Loop_03 against Floot_01):
                                // the one it replaces is the looping one (the cue's NS_Loop).
                                let (d, s) = (
                                    d_only
                                        .iter()
                                        .find(|n| {
                                            n.rsplit('/').next().is_some_and(|f| {
                                                f.to_ascii_lowercase().contains("loop")
                                            })
                                        })
                                        .copied()
                                        .unwrap(),
                                    s_only[0],
                                );
                                log(format!("  NS pair (loop): {file_name}: {d} -> {s}"));
                                let m = extra.entry((*def).clone()).or_default();
                                m.insert((*d).clone(), (*s).clone());
                                let (dn, sn) = (
                                    d.rsplit('/').next().unwrap_or(d.as_str()),
                                    s.rsplit('/').next().unwrap_or(s.as_str()),
                                );
                                if dn != sn {
                                    m.insert(dn.to_string(), sn.to_string());
                                }
                            } else if !d_only.is_empty() || !s_only.is_empty() {
                                // The names of most systems differ only by the hero/slot id and
                                // are paired by name above; what is left in the same folder
                                // on both sides, one against one, is the same effect under another
                                // number (Iron Fist Furious Flow's ult pillar: the cue's
                                // NS_105261_Release_05 against the skin's NS_391052306_Release_08).
                                // On by default for Iron Fist (1052); RS_LEFTOVER_PAIR=all for every
                                // hero, 0 off.
                                let leftover_on = match std::env::var("RS_LEFTOVER_PAIR") {
                                    Ok(v) => {
                                        !matches!(
                                            v.trim().to_ascii_lowercase().as_str(),
                                            "0" | "off" | "false" | "no"
                                        ) && (v.trim().eq_ignore_ascii_case("all")
                                            || v.trim() == "1"
                                            || v.contains(hero))
                                    }
                                    Err(_) => hero == "1052",
                                };
                                // Systems already given to a default system by name (the swaps map also lists
                                // every skin system under its own path: those do not count).
                                let taken_s: HashSet<String> = swaps
                                    .iter()
                                    .filter(|(k, v)| {
                                        let own = |prefix: &str| {
                                            v.get(prefix.len()..).map(|x| x.to_ascii_lowercase())
                                        };
                                        Some(k.as_str()) != own(&up).as_deref()
                                            && Some(k.as_str()) != own(&own_vfx).as_deref()
                                    })
                                    .map(|(_, v)| v.to_ascii_lowercase())
                                    .collect();
                                let s_left: Vec<&String> = s_only
                                    .iter()
                                    .copied()
                                    .filter(|n| !taken_s.contains(&n.to_ascii_lowercase()))
                                    .collect();
                                let d_left: Vec<&String> = d_only
                                    .iter()
                                    .copied()
                                    .filter(|n| !swaps.contains_key(&rel_d(n)))
                                    .collect();
                                let folder_of = |n: &str| -> String {
                                    let mut it = n.rsplit('/');
                                    it.next();
                                    it.next().unwrap_or("").to_ascii_lowercase()
                                };
                                if leftover_on
                                    && s_left.len() == 1
                                    && d_left.len() == 1
                                    && folder_of(s_left[0]) == folder_of(d_left[0])
                                {
                                    let (d, s) = (d_left[0], s_left[0]);
                                    log(format!("  NS pair (leftover): {file_name}: {d} -> {s}"));
                                    let m = extra.entry((*def).clone()).or_default();
                                    m.insert((*d).clone(), (*s).clone());
                                    let (dn, sn) = (
                                        d.rsplit('/').next().unwrap_or(d.as_str()),
                                        s.rsplit('/').next().unwrap_or(s.as_str()),
                                    );
                                    if dn != sn {
                                        m.insert(dn.to_string(), sn.to_string());
                                    }
                                } else {
                                    log(format!(
                                        "  NS unpaired: {file_name}: default-only {d_only:?}, skin-only {s_only:?}"
                                    ));
                                }
                            }
                            // Diagnostic (RS_TEST_HIT_AS_T03=1): the ult's hit system (Cloak &
                            // Dagger's NS_102571_Hit_01) is drawn with the skin's cocoon system
                            // (NS_102571_Trajectory_03), to tell whether that system renders at all.
                            if std::env::var_os("RS_TEST_HIT_AS_T03").is_some()
                                && file_name.contains("10257101")
                            {
                                let d = def_ns.iter().find(|n| n.ends_with("/NS_102571_Hit_01"));
                                let s = skin_ns
                                    .iter()
                                    .find(|n| n.ends_with("/NS_102571_Trajectory_03"));
                                if let (Some(d), Some(s)) = (d, s) {
                                    log(format!("  NS test: {file_name}: {d} -> {s}"));
                                    let m = extra.entry((*def).clone()).or_default();
                                    m.insert(d.clone(), s.clone());
                                    m.insert(
                                        "NS_102571_Hit_01".to_string(),
                                        "NS_102571_Trajectory_03".to_string(),
                                    );
                                }
                            }
                        }
                    }
                }
                let default_dir = format!("/Game/Marvel/Characters/{hero}/{target_id}/");
                let mut candidates: Vec<String> = game
                    .packages_under(&default_dir)
                    .par_iter()
                    .filter(|p| {
                        game.header_names(p)
                            .is_ok_and(|n| n.iter().any(|n| n.starts_with(&vfx)))
                    })
                    .cloned()
                    .collect();
                candidates.sort();
                // Systems the skin names differently from the default one (Attack_02 in the
                // default's second attack, Attack_07 in the skin's): pair what is left over on
                // each side when exactly one candidate remains per group (RS_NS_PAIR).
                // Tier 1: same folder and name apart from the trailing number (Attack_02 /
                // Attack_07, Charge_02 / Charge_01). Tier 2 (RS_NS_PAIR2): same ability (first
                // five digits of the folder) and name, for abilities the skin only ships under
                // another folder (102941 Release_01 / 102942 Release_03).
                if feature("RS_NS_PAIR", true) {
                    let leaf_of = |rel: &str| rel.rsplit('/').next().unwrap_or(rel).to_string();
                    let stem1 = |rel: &str| -> (String, String) {
                        let (dir, leaf) = rel.rsplit_once('/').unwrap_or(("", rel));
                        (
                            dir.to_string(),
                            leaf.trim_end_matches(|c: char| c.is_ascii_digit())
                                .to_string(),
                        )
                    };
                    let stem2 = |rel: &str| -> (String, String) {
                        let folder = rel.split('/').next().unwrap_or("");
                        let leaf = leaf_of(rel);
                        let leaf = leaf.strip_prefix("ns_").unwrap_or(&leaf);
                        let leaf = leaf.trim_start_matches(|c: char| c.is_ascii_digit());
                        (
                            folder.chars().take(5).collect(),
                            leaf.trim_end_matches(|c: char| c.is_ascii_digit())
                                .to_string(),
                        )
                    };
                    let mut matched: HashSet<String> = HashSet::new();
                    let mut d_left: Vec<String> = vec![];
                    for package in &candidates {
                        let Ok(ns) = game.header_names(package) else {
                            continue;
                        };
                        for n in ns.iter().filter(|n| n.starts_with(&vfx)) {
                            let rel = n[vfx.len()..].to_ascii_lowercase();
                            if !leaf_of(&rel).starts_with("ns_") {
                                continue;
                            }
                            if swaps.contains_key(&rel) {
                                matched.insert(rel);
                            } else {
                                d_left.push(rel);
                            }
                        }
                    }
                    d_left.sort();
                    d_left.dedup();
                    let skin_ns: Vec<String> = swaps
                        .keys()
                        .filter(|r| leaf_of(r).starts_with("ns_"))
                        .cloned()
                        .collect();
                    let mut new_pairs: Vec<(String, String)> = vec![];
                    let mut paired_d: HashSet<String> = HashSet::new();
                    for tier in 1..=2 {
                        if tier == 2 && std::env::var_os("RS_NS_PAIR2").is_none() {
                            break;
                        }
                        let key = |r: &str| if tier == 1 { stem1(r) } else { stem2(r) };
                        let mut ds: HashMap<(String, String), Vec<&String>> = HashMap::new();
                        for d in d_left.iter().filter(|d| !paired_d.contains(*d)) {
                            ds.entry(key(d)).or_default().push(d);
                        }
                        let mut ss: HashMap<(String, String), Vec<&String>> = HashMap::new();
                        for s in skin_ns
                            .iter()
                            .filter(|s| tier == 2 || !matched.contains(*s))
                        {
                            ss.entry(key(s)).or_default().push(s);
                        }
                        let mut found: Vec<(String, String)> = vec![];
                        for (k, d) in &ds {
                            if let (1, Some(s)) = (d.len(), ss.get(k)) {
                                if s.len() == 1 && d[0] != s[0] {
                                    found.push((d[0].clone(), s[0].clone()));
                                }
                            }
                        }
                        found.sort();
                        for (d, s) in found {
                            log(format!("  NS pair (tier {tier}): {d} -> {s}"));
                            paired_d.insert(d.clone());
                            new_pairs.push((d, s));
                        }
                    }
                    for (d, s) in new_pairs {
                        if let Some(p) = swaps.get(&s).cloned() {
                            swaps.insert(d, p);
                        }
                    }
                }
                // A cue placed over the default's as a subclass (a suffix cue) points at a copy of
                // the default cue (`<name>_Base`), and that copy is what names the default's
                // systems: the name swap has to reach it too, or the effect keeps the default's
                // look (Cloak & Dagger's casing around the ult). Heroes listed in
                // RS_BASE_NS (comma separated hero ids, or "all"); on for 1025 by default.
                {
                    let on = match std::env::var("RS_BASE_NS") {
                        Ok(v) => {
                            let v = v.trim().to_ascii_lowercase();
                            v == "all" || v.split(',').any(|h| h.trim() == hero)
                        }
                        Err(_) => hero == "1025",
                    };
                    if on {
                        let bases: Vec<String> = candidates
                            .iter()
                            .map(|p| format!("{p}_Base"))
                            .filter(|b| {
                                content_dir
                                    .join(b.trim_start_matches("/Game/"))
                                    .with_extension("uasset")
                                    .exists()
                            })
                            .collect();
                        candidates.extend(bases);
                    }
                }
                // The engine stores a name that ends in _<number> as the text without it plus a
                // separate number (NS_102881_Hit_2 is "NS_102881_Hit", 3, in every package's name
                // map; "_01" keeps its zero and stays whole). Systems named like that never matched
                // the swaps by text: map the text to the skin's system when both carry the same
                // number (Ultron's NS_102881_Hit_2).
                let numbered: HashMap<String, String> = swaps
                    .iter()
                    .filter_map(|(k, v)| {
                        let (kb, kn) = split_name_number(k)?;
                        let (vb, vn) = split_name_number(v)?;
                        (kn == vn).then(|| (kb.to_string(), vb.to_string()))
                    })
                    .collect();
                let mut swapped = 0;
                let scan_left = std::env::var_os("RS_FX_SCAN").is_some();
                let mut used_rel: HashSet<String> = HashSet::new();
                for package in &candidates {
                    let staged = content_dir
                        .join(package.trim_start_matches("/Game/"))
                        .with_extension("uasset");
                    let was_staged = staged.exists();
                    let file = if was_staged {
                        staged.clone()
                    } else {
                        game.extract_package(package, &work_dir.join("extract"))?
                    };
                    let all = names(&file)?;
                    let mut renames: HashMap<String, String> = all
                        .iter()
                        .filter(|n| n.starts_with(&vfx))
                        .filter_map(|n| {
                            // A name the file already has (from an override) just ends up
                            // listed twice, which the game accepts.
                            let rel_lc = n[vfx.len()..].to_ascii_lowercase();
                            let own = swaps.get(&rel_lc).or_else(|| numbered.get(&rel_lc))?;
                            // Diagnostic (RS_NS_CONTROL): point every swapped system at an asset
                            // that does not exist. If the in-game effects then disappear, this
                            // package is the one the game loads.
                            if ns_control(package) {
                                return Some((
                                    n.clone(),
                                    format!(
                                        "/Game/Marvel/VFX/Particles/Characters/RS_Control/{}",
                                        &n[vfx.len()..]
                                    ),
                                ));
                            }
                            Some((n.clone(), own.clone()))
                        })
                        .collect();
                    {
                        // The object name of an import is its own name-map entry: when the skin's
                        // system is called something else (Attack_07 for Attack_02), it has to be
                        // renamed too or the asset loads as nothing.
                        let shorts: Vec<(String, String)> = renames
                            .iter()
                            .filter_map(|(k, v)| {
                                let (a, b) = (k.rsplit('/').next()?, v.rsplit('/').next()?);
                                (a != b).then(|| (a.to_string(), b.to_string()))
                            })
                            .collect();
                        renames.extend(shorts);
                    }
                    if ns_control(package) {
                        // Audible version of the control: the sounds of the same packages also
                        // point at assets that do not exist, so they go silent if the mod's
                        // package is the one the game plays.
                        let wwise = "/Game/Marvel/Wwise/Assets/WwiseEvents/";
                        let silent: Vec<(String, String)> = all
                            .iter()
                            .filter(|n| n.starts_with(wwise))
                            .map(|n| {
                                (
                                    n.clone(),
                                    n.replacen(wwise, &format!("{wwise}RS_Control/"), 1),
                                )
                            })
                            .collect();
                        renames.extend(silent);
                    }
                    if scan_left {
                        // Effects the default package names that stay the default's, and the
                        // skin systems that did get used.
                        let mut left: Vec<String> = all
                            .iter()
                            .filter(|n| n.starts_with(&vfx))
                            .filter(|n| !swaps.contains_key(&n[vfx.len()..].to_ascii_lowercase()))
                            .map(|n| n[vfx.len()..].to_string())
                            .collect();
                        left.sort();
                        left.dedup();
                        if !left.is_empty() {
                            log(format!("  NS left default: {package}: {left:?}"));
                        }
                        for n in all.iter().filter(|n| n.starts_with(&vfx)) {
                            let rel = n[vfx.len()..].to_ascii_lowercase();
                            if swaps.contains_key(&rel) {
                                used_rel.insert(rel);
                            }
                        }
                    }
                    let extra_key = package.strip_suffix("_Base").unwrap_or(package);
                    if let Some(x) = extra.get(extra_key) {
                        renames.extend(x.iter().map(|(k, v)| (k.clone(), v.clone())));
                    }
                    // A summoner cue (the ghost that leaves a hit enemy: Doctor Strange's ult
                    // pulls the soul out) dresses its ghost mesh in a material named by the
                    // cue itself (SoulMaterial), which the system swap does not reach: the
                    // ghost came out in the default's colour. When the default's cue and the
                    // skin's each name exactly one VFX material and they differ, the default
                    // takes the skin's (RS_SOUL_MATERIAL=0 turns this off).
                    if feature("RS_SOUL_MATERIAL", true) && package.contains("/Cue_Summoner_Loop_")
                    {
                        let skin_pkg =
                            format!("{up}{}", package.rsplit('/').next().unwrap_or(package));
                        if let Some(skin_names) = game
                            .extract_package(&skin_pkg, &work_dir.join("scan"))
                            .ok()
                            .and_then(|f| names(&f).ok())
                        {
                            let mat = "/Game/Marvel/VFX/Materials/";
                            let d: Vec<&String> =
                                all.iter().filter(|n| n.starts_with(mat)).collect();
                            let s: Vec<&String> =
                                skin_names.iter().filter(|n| n.starts_with(mat)).collect();
                            if d.len() == 1 && s.len() == 1 && d[0] != s[0] {
                                let leaf = |x: &str| x.rsplit('/').next().unwrap_or(x).to_string();
                                log(format!(
                                    "  Soul material: {} -> {} in {package}",
                                    leaf(d[0]),
                                    leaf(s[0])
                                ));
                                renames.insert(leaf(d[0]), leaf(s[0]));
                                renames.insert(d[0].clone(), s[0].clone());
                            }
                        }
                    }
                    // Cue-level audio ids (RS_CUE_AUDIO, default on): a skin's cue that sets its own
                    // LoopAudioID (Jubilee Snowy Sparkler's ult music, 10645104) keeps the default's
                    // when the cue is left to the name swap, so the music never changed.
                    let cue_audio: Option<(i32, i32, u32)> = if feature("RS_CUE_AUDIO", true)
                        && !package.ends_with("/Cue_Buff_10166102_BP")
                    {
                        let leaf = package.rsplit('/').next().unwrap_or(package);
                        let base = leaf
                            .rsplit('_')
                            .nth(1)
                            .and_then(|n| n.parse::<i32>().ok())
                            .unwrap_or(0);
                        if leaf.starts_with("Cue_") && base >= 1_000_000 {
                            game.extract_package(&format!("{up}{leaf}"), &work_dir.join("scan"))
                                .ok()
                                .and_then(|f| skin_cue_audio(&f, base).ok().flatten())
                                .map(|(want, first)| (base, want, first))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if renames.is_empty() && cue_audio.is_none() {
                        continue;
                    }
                    let dst = if was_staged {
                        staged
                    } else {
                        stage(&file, &content_dir, package)?
                    };
                    relocate_package(&dst, package, &renames)?;
                    if let Some((base, want, first)) = cue_audio {
                        match apply_cue_audio(&dst, base, want, first) {
                            Ok(true) => log(format!("  Cue audio: AudioID {want} in {package}")),
                            Ok(false) => log(format!(
                                "  Cue audio: AudioID {want} not applied in {package} (the default's first property differs)"
                            )),
                            Err(e) => log(format!("  Cue audio: {package}: {e:#}")),
                        }
                    }
                    if package.ends_with("/Cue_Buff_10166102_BP") {
                        // The default Buff cue overrides User.IsEnemy / User.Size_Main on its
                        // Niagara component (two 8-byte value blocks, each [0.0][1.0] and
                        // [0.0][-3.35]); the skin's cue only names the system, so the swapped
                        // system keeps the default's size and the aura lands in the wrong place
                        // (and Envious Emerald's is not visible). RS_BUFF_VARIANT picks the value
                        // to try (0 = untouched, 1 = first block's 1.0 -> 0.0, 2 = second block's
                        // -3.35 -> 0.0, 3 = second block's -3.35 -> 1.0, 4 = both blocks -> 0.0).
                        let variant: u32 = std::env::var("RS_BUFF_VARIANT")
                            .ok()
                            .and_then(|v| v.trim().parse().ok())
                            // The 8 bytes after the parameter data are the component's
                            // RelativeRotation (Pitch -90 in the default's cue, which turns the
                            // effect upright for the pelvis bone); the skins attach to the root
                            // bone and leave it at 0. Variant 2 sets it to 0 (and keeps
                            // Size_Main 1.0): right for both Seaside Siren and Envious Emerald.
                            .unwrap_or(2);
                        let one = 1.0f32.to_le_bytes();
                        let block = |a: [u8; 4], b: [u8; 4]| -> Vec<u8> {
                            let mut v = vec![8, 0, 0, 0, 0, 0, 0, 0];
                            v.extend_from_slice(&a);
                            v.extend_from_slice(&[8, 0, 0, 0, 0, 0, 0, 0]);
                            v.extend_from_slice(&b);
                            v
                        };
                        let zero = 0.0f32.to_le_bytes();
                        let neg = [0u8, 128, 86, 192];
                        let orig = block(one, neg);
                        let rep = match variant {
                            1 => Some(block(zero, neg)),
                            2 => Some(block(one, zero)),
                            3 => Some(block(one, one)),
                            4 => Some(block(zero, zero)),
                            5 => Some(block(zero, one)),
                            _ => None,
                        };
                        if let Some(rep) = rep {
                            let n = patch_unique(&dst.with_extension("uexp"), &orig, &rep)?;
                            log(format!(
                                "  Buff aura: variant {variant} applied to {package} ({n} match(es))"
                            ));
                        }
                    }
                    if package.ends_with("/Cue_Buff_10166102_BP") {
                        // Envious Emerald's own cue lifts its system 30 units (WithOffset
                        // attach); RS_BUFF_RAISE=<z> overrides (0 = off).
                        let z: f64 = std::env::var("RS_BUFF_RAISE")
                            .ok()
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(if fx_skin == "1016002" { 30.0 } else { 0.0 });
                        if z != 0.0 {
                            match raise_buff_component(&dst, z) {
                                Ok(n) => log(format!(
                                    "  Buff aura: raised {n} component(s) of {package} by {z}"
                                )),
                                Err(e) => log(format!("  Buff aura: raise: {e:#}")),
                            }
                        }
                    }
                    if package.ends_with("/Cue_Buff_10166102_BP") && feature("RS_BUFF_AUDIO", true)
                    {
                        let skin_pkg =
                            format!("{up}{}", package.rsplit('/').next().unwrap_or(package));
                        let base = package
                            .rsplit('_')
                            .nth(1)
                            .and_then(|n| n.parse::<i32>().ok())
                            .unwrap_or(0);
                        match game
                            .extract_package(&skin_pkg, &work_dir.join("scan"))
                            .and_then(|f| copy_loop_audio(&dst, &f, base))
                        {
                            Ok(Some(id)) => log(format!(
                                "  Buff audio: LoopAudioID {base} -> {id} in {package}"
                            )),
                            Ok(None) => log(format!("  Buff audio: nothing to copy for {package}")),
                            Err(e) => log(format!("  Buff audio: {package}: {e:#}")),
                        }
                    }
                    if extra.contains_key(extra_key) {
                        // The skin's cue sets IsEnemy to 0 on the swapped system (the default has
                        // 1.0, which is what colours it as an enemy effect): EndPos (0,0,5000),
                        // IsEnemy 1.0, Width 1.0  ->  IsEnemy 0.0.
                        let n = patch_unique(
                            &dst.with_extension("uexp"),
                            &[
                                0, 0, 0, 0, 0, 0, 0, 0, 0, 64, 156, 69, 0, 0, 128, 63, 0, 0, 128,
                                63,
                            ],
                            &[
                                0, 0, 0, 0, 0, 0, 0, 0, 0, 64, 156, 69, 0, 0, 0, 0, 0, 0, 128, 63,
                            ],
                        )?;
                        log(format!(
                            "  NS pair: IsEnemy patched in {package} ({n} match(es))"
                        ));
                    }
                    // Loki's Buff cue (the aura on the transformed hero): the default's cue
                    // attaches its system to the pelvis through CueUserData_AttachCharacter, the
                    // skin's cue to the root bone, which is where the real skins' aura (a column
                    // from the feet) comes from. The name swap kept the default's socket, so the
                    // aura sat in the wrong place. Copy the skin's socket (RS_ATTACH_COPY=0 off).
                    if feature("RS_ATTACH_COPY", target_id.starts_with("1016"))
                        && (package.contains("/Cue_Buff_") || feature("RS_ATTACH_COPY_ALL", false))
                    {
                        let skin_pkg =
                            format!("{up}{}", package.rsplit('/').next().unwrap_or(package));
                        match game.extract_package(&skin_pkg, &work_dir.join("scan")) {
                            Err(e) => log(format!("  Attach socket: {skin_pkg}: {e:#}")),
                            Ok(skin_file) => match copy_attach_socket(&dst, &skin_file) {
                                Ok(0) => {
                                    log(format!("  Attach socket: nothing to copy for {package}"))
                                }
                                Ok(n) => log(format!(
                                    "  Attach socket: {n} attachment(s) of {package} take the skin's socket"
                                )),
                                Err(e) => log(format!("  Attach socket: {package}: {e:#}")),
                            },
                        }
                    }
                    // The skin's cue can set bAbsoluteRotation on a component (Morning Dew's ult
                    // floor): the NS swap would lose it. On by default for Mantis only so far
                    // (RS_ABS_ROTATION=1 for every hero, 0 for none).
                    if feature("RS_ABS_ROTATION", target_id.starts_with("1020")) {
                        let skin_pkg =
                            format!("{up}{}", package.rsplit('/').next().unwrap_or(package));
                        if let Ok(skin_file) =
                            game.extract_package(&skin_pkg, &work_dir.join("scan"))
                        {
                            match copy_absolute_rotation(&dst, &skin_file) {
                                Ok(0) => {
                                    // No bAbsoluteRotation in the skin's cue. The default's cue
                                    // attaches its systems to the skeleton's "root" bone (they sway
                                    // with the attack animations); a skin cue without that socket
                                    // attaches to the actor itself (Mantis Chronal Harmony).
                                    if feature("RS_ATTACH_FIX", true)
                                        && (package.contains("/Cue_Scope_")
                                            || feature("RS_ATTACH_FIX_ALL", false))
                                    {
                                        match clear_attach_socket(&dst, &skin_file) {
                                            Ok(0) => {}
                                            Ok(n) => log(format!(
                                                "  Attach socket: {n} attachment(s) of {package} no longer use the root bone"
                                            )),
                                            Err(e) => {
                                                log(format!("  Attach socket: {package}: {e:#}"))
                                            }
                                        }
                                    }
                                }
                                Ok(n) => log(format!(
                                    "  Absolute rotation: {n} component(s) of {package} follow the skin's cue"
                                )),
                                Err(e) => log(format!("  Absolute rotation: {package}: {e:#}")),
                            }
                        }
                    }
                    log(format!(
                        "  NS swap: {package} ({} asset(s){})",
                        renames.len(),
                        if was_staged {
                            ", on top of an override"
                        } else {
                            ""
                        }
                    ));
                    swapped += 1;
                }
                // The pull's orb (Cue_Buff_Loop_10385107, NS_103811_Hit_01) has no skin version
                // but the same IsEnemy = 1.0 constant (ParameterData of one float).
                // Not applied by default: the skin has no version of this cue either, so the
                // orb is probably the same in the real skin (RS_ORB_FIX forces IsEnemy = 0).
                if std::env::var_os("RS_ORB_FIX").is_some() {
                    for (rel, pkg) in index.cues.get(target_id.as_str()).into_iter().flatten() {
                        if !rel.ends_with("Cue_Buff_Loop_10385107_BP") {
                            continue;
                        }
                        let staged = content_dir
                            .join(pkg.trim_start_matches("/Game/"))
                            .with_extension("uasset");
                        if !staged.exists() {
                            let file = game.extract_package(pkg, &work_dir.join("extract"))?;
                            let dst = stage(&file, &content_dir, pkg)?;
                            relocate_package(&dst, pkg, &HashMap::new())?;
                        }
                        let n = patch_unique(
                            &staged.with_extension("uexp"),
                            &[4, 0, 0, 0, 0, 0, 128, 63],
                            &[4, 0, 0, 0, 0, 0, 0, 0],
                        )?;
                        log(format!("  Orb: IsEnemy patched in {pkg} ({n} match(es))"));
                    }
                }
                if scan_left {
                    let mut unused: Vec<&String> = swaps
                        .iter()
                        .filter(|(rel, _)| !used_rel.contains(*rel))
                        .map(|(_, p)| p)
                        .collect();
                    unused.sort();
                    for p in unused {
                        log(format!("  NS skin unused: {p}"));
                    }
                }
                log(format!(
                    "  NS swap: {swapped} package(s) of {} candidate(s); {upgraded} upgraded + {} skin effect asset(s) available",
                    candidates.len(),
                    swaps.len() - upgraded
                ));
            }
        }

        // Default cues that dress a model of the hero in the default skin's material
        // instances (Cloak & Dagger's form-swap "ghost": a vice mesh whose OverrideMaterials
        // list /1025001/Materials/10250/MI_1025001_10250_*) keep those materials on the
        // skin's mesh, and the list follows the default mesh's slot order, not the skin's:
        // the ghost comes out with the wrong textures. The skin's own cues leave the
        // materials out, so the default's entries are emptied (the mesh's own materials show;
        // the VFX materials in the same list stay). Heroes in RS_VICE_MATERIALS (comma
        // separated ids, or "all"); on for 1025.
        if options.effects && source_id != target_id && retexture.is_none() && target_id.len() == 7
        {
            let hero = &target_id[..4];
            let on = match std::env::var("RS_VICE_MATERIALS") {
                Ok(v) => {
                    let v = v.trim().to_ascii_lowercase();
                    v == "all" || v.split(',').any(|h| h.trim() == hero)
                }
                Err(_) => hero == "1025",
            };
            if on {
                let def_dir = format!("/Game/Marvel/Characters/{hero}/{target_id}/Materials/");
                // A skin whose mesh carries VFX materials of its own (Coastal Couple's water
                // cape: /Game/Marvel/VFX/Materials/Characters/<hero>/...) has those in slots the
                // default's ghost overrides with the default's VFX materials (MI_1025Body_1_*,
                // slot by slot): they cover the cape (black blob, no cape). Empty them too.
                let vfx_dir = format!("/Game/Marvel/VFX/Materials/Characters/{hero}/");
                let mesh_dir = format!("/Game/Marvel/Characters/{hero}/{target_id}/Meshes/");
                let skin_vfx = feature("RS_VICE_VFX", true)
                    && meshes.iter().any(|(_, pkg)| {
                        game.extract_package(pkg, &work_dir.join("extract"))
                            .ok()
                            .and_then(|f| names(&f).ok())
                            .is_some_and(|n| n.iter().any(|x| x.starts_with(&vfx_dir)))
                    });
                if skin_vfx {
                    log("  Vice materials: the skin's mesh has VFX materials of its own".into());
                }
                let mut done = 0;
                // A placed suffix cue keeps the default cue as `<name>_Base`: its overrides too.
                let mut vice_cues: Vec<(String, String)> = Vec::new();
                for (rel, pkg) in index.cues.get(target_id.as_str()).into_iter().flatten() {
                    vice_cues.push((rel.clone(), pkg.clone()));
                    let base = format!("{pkg}_Base");
                    let staged_base = content_dir
                        .join(base.trim_start_matches("/Game/"))
                        .with_extension("uasset");
                    if staged_base.exists() {
                        vice_cues.push((rel.clone(), base));
                    }
                }
                for (rel, pkg) in &vice_cues {
                    if !rel.contains("Cue_Ability_") && !rel.contains("Cue_Scope_") {
                        continue;
                    }
                    let staged = content_dir
                        .join(pkg.trim_start_matches("/Game/"))
                        .with_extension("uasset");
                    let was_staged = staged.exists();
                    let file = if was_staged {
                        staged.clone()
                    } else {
                        match game.extract_package(pkg, &work_dir.join("extract")) {
                            Ok(f) => f,
                            Err(_) => continue,
                        }
                    };
                    let cue_names = match names(&file) {
                        Ok(n) => n,
                        Err(_) => continue,
                    };
                    if !cue_names.iter().any(|n| n.starts_with(&def_dir)) {
                        continue;
                    }
                    // Only a cue that dresses a mesh of the default skin (a ghost), not any cue
                    // that happens to name a VFX material.
                    let clear_vfx = skin_vfx && cue_names.iter().any(|n| n.starts_with(&mesh_dir));
                    let Some(none_idx) = cue_names.iter().position(|n| n == "None") else {
                        continue;
                    };
                    // An override entry is a soft object path: package name, asset name
                    // (each an FName: index + number) and an empty sub-path (length 0).
                    let mut uexp = match std::fs::read(file.with_extension("uexp")) {
                        Ok(u) => u,
                        Err(_) => continue,
                    };
                    let word = |v: usize| (v as i32).to_le_bytes();
                    let mut emptied = 0;
                    for (pi, n) in cue_names.iter().enumerate() {
                        if !(n.starts_with(&def_dir) || (clear_vfx && n.starts_with(&vfx_dir))) {
                            continue;
                        }
                        let obj = n.rsplit('/').next().unwrap_or(n);
                        let Some(ai) = cue_names.iter().position(|m| m == obj) else {
                            continue;
                        };
                        let mut pat = Vec::new();
                        for v in [word(pi), word(0), word(ai), word(0), word(0)] {
                            pat.extend_from_slice(&v);
                        }
                        let mut rep = Vec::new();
                        for v in [word(none_idx), word(0), word(none_idx), word(0), word(0)] {
                            rep.extend_from_slice(&v);
                        }
                        let mut i = 0;
                        while i + pat.len() <= uexp.len() {
                            if uexp[i..i + pat.len()] == pat[..] {
                                uexp[i..i + pat.len()].copy_from_slice(&rep);
                                emptied += 1;
                                i += pat.len();
                            } else {
                                i += 1;
                            }
                        }
                    }
                    if emptied == 0 {
                        continue;
                    }
                    let dst = if was_staged {
                        staged
                    } else {
                        stage(&file, &content_dir, pkg)?
                    };
                    std::fs::write(dst.with_extension("uexp"), &uexp)?;
                    relocate_package(&dst, pkg, &HashMap::new())?;
                    log(format!(
                        "  Vice materials: {pkg} ({emptied} override(s) emptied)"
                    ));
                    done += 1;
                }
                if done == 0 {
                    log(
                        "  Vice materials: no default cue overrides the default's materials".into(),
                    );
                }
            }
        }

        // The preview of a placed model (Loki's mirror clone before it is positioned: the
        // diamond with a hologram of Loki, Cue_TraceActor_10165101_BP) dresses the hero's mesh
        // in the default skin's hologram materials (Materials/Mirror/MI_<default>_*). The
        // skin's mesh sits on the default's path with other slots, so the preview came out
        // with the wrong colours (orange hair, grey body). Every skin has its own set of
        // those materials under Materials/Mirror/ (MI_<skin>_*): point the cue at them when
        // they exist (RS_MIRROR_MATERIALS=0 turns this off).
        if options.effects
            && source_id != target_id
            && target_id.len() == 7
            && !trace_placed
            && feature("RS_MIRROR_MATERIALS", true)
        {
            let hero = &target_id[..4];
            // A recolor has no hologram cue and no mesh of its own: it is drawn on its base
            // skin's mesh, so the slots (and the order of the list) are the base skin's, and
            // only the materials are the recolor's own (Materials/Mirror/MI_<recolor>_*).
            let mir_skin: String = retexture
                .as_ref()
                .map_or(source_id.to_string(), |r| r.base_skin.clone());
            let def_mirror =
                format!("/Game/Marvel/Characters/{hero}/{target_id}/Materials/Mirror/");
            let skin_mirror_list: Vec<String> = game.packages_under(&format!(
                "/Game/Marvel/Characters/{hero}/{mir_skin}/Materials/Mirror/"
            ));
            let skin_mirror: HashSet<String> = skin_mirror_list
                .iter()
                .map(|p| p.to_ascii_lowercase())
                .collect();
            if skin_mirror.is_empty() && retexture.is_none() {
                log("  Mirror materials: the skin has none of its own".into());
            } else {
                for (rel, pkg) in index.cues.get(target_id.as_str()).into_iter().flatten() {
                    if !rel.contains("TraceActor") {
                        continue;
                    }
                    let staged = content_dir
                        .join(pkg.trim_start_matches("/Game/"))
                        .with_extension("uasset");
                    let was_staged = staged.exists();
                    let file = if was_staged {
                        staged.clone()
                    } else {
                        match game.extract_package(pkg, &work_dir.join("extract")) {
                            Ok(f) => f,
                            Err(_) => continue,
                        }
                    };
                    let Ok(cue_names) = names(&file) else {
                        continue;
                    };
                    let mut renames: HashMap<String, String> = HashMap::new();
                    // The hologram's own mesh is a plain "SK_<hero>" next to the hero's mesh,
                    // not the one the skin's mesh was moved onto, so with a skin it kept the
                    // default's shape (horns, mask, ears) under the skin's textures. Point it
                    // at the skin's mesh, which sits on SK_<hero>_<default> (RS_MIRROR_MESH=0
                    // turns this off). Off by default: with it on the hologram vanished in game,
                    // so RS_MIRROR_MESH=1 only for experiments.
                    if feature("RS_MIRROR_MESH", false) {
                        let def_mesh =
                            format!("/Game/Marvel/Characters/{hero}/{target_id}/Meshes/SK_{hero}");
                        if cue_names.iter().any(|n| n == &def_mesh) {
                            let new_leaf = format!("SK_{hero}_{target_id}");
                            renames.insert(def_mesh.clone(), format!("{}_{target_id}", def_mesh));
                            renames.insert(format!("SK_{hero}"), new_leaf);
                            log(format!("  Mirror mesh: SK_{hero} -> SK_{hero}_{target_id}"));
                        }
                    }
                    for n in cue_names
                        .iter()
                        .filter(|n| n.starts_with(&def_mirror) && mir_skin != target_id.as_str())
                    {
                        let new_pkg = n.replace(&target_id[..], &mir_skin[..]);
                        if !skin_mirror.contains(&new_pkg.to_ascii_lowercase()) {
                            continue;
                        }
                        let leaf = |x: &str| x.rsplit('/').next().unwrap_or(x).to_string();
                        renames.insert(leaf(n), leaf(&new_pkg));
                        renames.insert(n.clone(), new_pkg);
                    }
                    // The skin's mesh has more (and differently named) slots than the default's
                    // (Body_01/Body_02, Equip_02_01, Equip_05..07 ...): a slot the cue has no entry
                    // for keeps its normal material and leaks out of the hologram (mask, ears).
                    // Give the entries the skin does not use (Hair_03, Tooth, LOD_MAT ...) to the
                    // skin's leftover Mirror materials, same category first (RS_MIRROR_EXTRA=0
                    // turns this off).
                    if feature("RS_MIRROR_EXTRA", true) && mir_skin != target_id.as_str() {
                        let leaf = |x: &str| x.rsplit('/').next().unwrap_or(x).to_string();
                        let cat = |l: &str| -> String {
                            let rest = l.splitn(3, '_').nth(2).unwrap_or(l);
                            rest.split('_').next().unwrap_or(rest).to_ascii_lowercase()
                        };
                        let used: HashSet<String> =
                            renames.values().map(|v| v.to_ascii_lowercase()).collect();
                        let mut free_def: Vec<String> = cue_names
                            .iter()
                            .filter(|n| n.starts_with(&def_mirror) && !renames.contains_key(*n))
                            .cloned()
                            .collect();
                        free_def.sort();
                        let mut free_skin: Vec<String> = skin_mirror_list
                            .iter()
                            .filter(|p| !used.contains(&p.to_ascii_lowercase()))
                            .filter(|p| leaf(p).starts_with("MI_"))
                            .cloned()
                            .collect();
                        free_skin.sort();
                        let mut pairs: Vec<(String, String)> = Vec::new();
                        let mut rest_def: Vec<String> = Vec::new();
                        for d in free_def {
                            let c = cat(&leaf(&d));
                            if let Some(i) = free_skin.iter().position(|sk| cat(&leaf(sk)) == c) {
                                pairs.push((d, free_skin.remove(i)));
                            } else {
                                rest_def.push(d);
                            }
                        }
                        for d in rest_def {
                            if free_skin.is_empty() {
                                log(format!("  Mirror extra: {} stays unused", leaf(&d)));
                                continue;
                            }
                            pairs.push((d, free_skin.remove(0)));
                        }
                        for (d, sk) in pairs {
                            log(format!("  Mirror extra: {} -> {}", leaf(&d), leaf(&sk)));
                            renames.insert(leaf(&d), leaf(&sk));
                            renames.insert(d, sk);
                        }
                        for sk in &free_skin {
                            log(format!(
                                "  Mirror extra: skin material without an entry: {}",
                                leaf(sk)
                            ));
                        }
                    }
                    if renames.is_empty() && retexture.is_none() {
                        continue;
                    }
                    let mut own_recolor = false;
                    let dst = if was_staged {
                        staged
                    } else {
                        stage(&file, &content_dir, pkg)?
                    };
                    if !renames.is_empty() {
                        relocate_package(&dst, pkg, &renames)?;
                    }
                    log(format!(
                        "  Mirror materials: {pkg} ({} name(s) point at the skin's set)",
                        renames.len()
                    ));
                    // The names alone cannot reorder the hologram's material list, and the
                    // list follows the slots of the mesh: the mesh on the default's path is the
                    // skin's, whose slots are in the order of the skin's own hologram cue. Give
                    // the default's cue that list as it is (RS_MIRROR_ORDER=0 turns this off).
                    if feature("RS_MIRROR_ORDER", true) {
                        // A recolor that ships a hologram cue of its own (Indigo Illusion,
                        // Crimson Cunning) gives its list as it is; one without (the Seaside
                        // recolors) takes the base skin's list, fixed slot by slot below.
                        own_recolor = retexture.is_some()
                            && index
                                .cues
                                .get(source_id.as_str())
                                .into_iter()
                                .flatten()
                                .any(|(rel, _)| rel.contains("TraceActor"));
                        let order_skin: String = if own_recolor {
                            source_id.to_string()
                        } else {
                            mir_skin.clone()
                        };
                        let own = index
                            .cues
                            .get(order_skin.as_str())
                            .into_iter()
                            .flatten()
                            .find(|(rel, _)| rel.contains("TraceActor"))
                            .map(|(_, p)| p.clone())
                            .filter(|_| order_skin != target_id.as_str());
                        match own {
                            None if order_skin == target_id.as_str() => {}
                            None => {
                                log("  Mirror order: the skin has no hologram cue of its own"
                                    .into())
                            }
                            Some(skin_pkg) => match game
                                .extract_package(&skin_pkg, &work_dir.join("scan"))
                            {
                                Err(e) => log(format!("  Mirror order: {skin_pkg}: {e:#}")),
                                Ok(skin_file) => match copy_mirror_materials(&dst, &skin_file) {
                                    Ok(n) => log(format!(
                                        "  Mirror order: {pkg} takes the skin's {n} material slot(s) in order"
                                    )),
                                    Err(e) => log(format!("  Mirror order: {pkg}: {e:#}")),
                                },
                            },
                        }
                    }
                    // A recolor: the list now holds the base skin's hologram materials (or the
                    // default's, for a recolor of the default); point each at the recolor's own
                    // Materials/Mirror/MI_<recolor>_* of the same name.
                    if retexture.is_some() && !own_recolor {
                        let rec_dir =
                            format!("/Game/Marvel/Characters/{hero}/{source_id}/Materials/Mirror/");
                        let rec_set: HashSet<String> = game
                            .packages_under(&rec_dir)
                            .iter()
                            .map(|p| p.to_ascii_lowercase())
                            .collect();
                        let base_dir =
                            format!("/Game/Marvel/Characters/{hero}/{mir_skin}/Materials/Mirror/");
                        let mut r2: HashMap<String, String> = HashMap::new();
                        let mut left: Vec<String> = Vec::new();
                        if let Ok(now) = names(&dst) {
                            let leaf = |x: &str| x.rsplit('/').next().unwrap_or(x).to_string();
                            for n in now.iter().filter(|n| n.starts_with(&base_dir)) {
                                let new_pkg = n.replace(&mir_skin[..], &source_id[..]);
                                if rec_set.contains(&new_pkg.to_ascii_lowercase()) {
                                    r2.insert(leaf(n), leaf(&new_pkg));
                                    r2.insert(n.clone(), new_pkg);
                                } else {
                                    left.push(leaf(n));
                                }
                            }
                        }
                        if !r2.is_empty() {
                            match relocate_package(&dst, pkg, &r2) {
                                Ok(_) => log(format!(
                                    "  Mirror recolor: {pkg} ({} name(s) point at {source_id}'s hologram materials)",
                                    r2.len() / 2
                                )),
                                Err(e) => log(format!("  Mirror recolor: {pkg}: {e:#}")),
                            }
                        }
                        for l in left {
                            log(format!(
                                "  Mirror recolor: {source_id} has no {l}; the base's stays"
                            ));
                        }
                        // The recolor's blueprint dresses the base mesh slot by slot (its Mesh
                        // Materials_SoftPtr), under other names than the base's own list
                        // (slot 0 is Equip_03 in the hologram of the base, Equip_02 in the
                        // recolor's): give each slot the Mirror twin of the recolor's material.
                        let cb = format!(
                            "/Game/Marvel/Characters/{hero}/{source_id}/{source_id}_ChildBP"
                        );
                        match game.extract_package(&cb, &work_dir.join("rbp")) {
                            Err(e) => log(format!("  Mirror recolor: {cb}: {e:#}")),
                            Ok(cf) => {
                                match recolor_mirror_slots(&dst, &cf, hero, source_id, &rec_set) {
                                    Ok(changed) => {
                                        for (i, l) in changed {
                                            log(format!("  Mirror recolor: slot {i} -> {l}"));
                                        }
                                    }
                                    Err(e) => log(format!("  Mirror recolor: slots: {e:#}")),
                                }
                            }
                        }
                    }
                }
            }
        }

        // RS_SET_SWITCH (default on, "0" turns it off): an ability montage keeps one set of notifies per skin,
        // each tagged with SkinID (the last three digits of the skin id, 1 for the default
        // skin) and SkinSlotID (0, or 39<skin id> for the unlockable effects). The game plays
        // the set that matches the equipped skin, which is always the default's here. Retag the
        // skin's unlockable set as the default's (1, 0) and park the default's own (1 -> 9999),
        // so the montage plays the skin's effects and sounds (including the "_lvup" ones).
        // Cloak & Dagger (1025): their ult montage plays the default's own sounds and the skin's
        // custom ones (Coastal Couple's "q_end_play"). Parking the default set as well made the
        // ult's cocoon disappear, so for 1025 only the skin's set is retagged and the default's
        // stays (RS_SET_PARK=1 parks it for them too, RS_SET_PARK=0 never parks).
        // Iron Fist (1052): the skin's own whoosh sounds are silent when the default skin is
        // equipped, and the default's whoosh set is what plays the wind, so it is not parked either.
        // Deadpool (1057): the skin's diary/upgrade notifies play suffix cues (..._002_BP) the
        // default does not have, and parking the default's set left the diary black.
        if feature("RS_SET_SWITCH", true) && source_id != target_id {
            let park = feature(
                "RS_SET_PARK",
                !(target_id.starts_with("1025")
                    || target_id.starts_with("1052")
                    || target_id.starts_with("1057")),
            );
            let skin = retexture
                .as_ref()
                .map_or(source_id, |r| &r.base_skin)
                .to_string();
            if skin.len() == 7 {
                let tail: i64 = skin[4..].parse().unwrap_or(0);
                let slot: i64 = fx_slot_name(game, &skin[..4], &skin).parse().unwrap_or(0);
                let needle = format!("/{skin}/");
                let mut files: Vec<PathBuf> = crate::walk(&content_dir)
                    .into_iter()
                    .filter(|f| f.extension().is_some_and(|e| e == "uasset"))
                    .filter(|f| {
                        f.to_string_lossy()
                            .replace('\\', "/")
                            .contains("/Animations/")
                    })
                    .collect();
                files.sort();
                let mut total = 0;
                for file in files {
                    if !names(&file)
                        .unwrap_or_default()
                        .iter()
                        .any(|n| n.contains(&needle))
                    {
                        continue;
                    }
                    let label = file
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    match switch_notify_set(&file, &work_dir.join("switch"), tail, slot, park) {
                        Ok((0, _)) if slot != 0 && feature("RS_PLAIN_SWITCH", true) => {
                            // No unlockable set for the slot. The skin's plain set (SkinID =
                            // tail, slot 0) is still the one the real skin plays; the default
                            // set only names the effects the name swap could carry over. When
                            // the skin's set names Niagara systems the default one has no
                            // counterpart for (Luna Snow's skating: the skin's MoveLoop_02 and
                            // _03, which the default's set can't show, while its MoveLoop_01
                            // played twice and never stopped) play the skin's set instead.
                            let pkg = file
                                .strip_prefix(&content_dir)
                                .ok()
                                .map(|r| {
                                    format!(
                                        "/Game/{}",
                                        r.with_extension("").to_string_lossy().replace('\\', "/")
                                    )
                                })
                                .unwrap_or_default();
                            let hero = &skin[..4];
                            let rels = |names: &[String], prefix: &str| -> HashSet<String> {
                                names
                                    .iter()
                                    .filter(|n| n.starts_with(prefix))
                                    .filter(|n| {
                                        n.rsplit('/').next().is_some_and(|f| f.starts_with("NS_"))
                                    })
                                    .map(|n| n[prefix.len()..].to_ascii_lowercase())
                                    .collect()
                            };
                            let orig = game.header_names(&pkg).unwrap_or_default();
                            let skin_rels = rels(
                                &orig,
                                &format!("/Game/Marvel/VFX/Particles/Characters/{hero}/{skin}/"),
                            );
                            let def_rels = rels(
                                &orig,
                                &format!(
                                    "/Game/Marvel/VFX/Particles/Characters/{hero}/{target_id}/"
                                ),
                            );
                            let own_only = skin_rels.iter().any(|r| !def_rels.contains(r));
                            let res = if own_only {
                                switch_notify_set(&file, &work_dir.join("switch"), tail, 0, park)
                            } else {
                                Ok((0, 0))
                            };
                            match res {
                                Ok((0, _)) => log(format!(
                                    "  Set switch: {label}: no notify set for slot {slot}"
                                )),
                                Ok((moved, parked)) => {
                                    total += 1;
                                    log(format!(
                                        "  Set switch: {label}: skin's own set (slot 0): {moved} notify(ies) retagged to (1, 0), {parked} default one(s) parked"
                                    ));
                                }
                                Err(e) => log(format!("  Set switch: {label} left as is: {e:#}")),
                            }
                        }
                        Ok((0, _)) => log(format!(
                            "  Set switch: {label}: no notify set for slot {slot}"
                        )),
                        Ok((moved, parked)) => {
                            total += 1;
                            log(format!(
                                "  Set switch: {label}: {moved} notify(ies) retagged to (1, 0), {parked} default one(s) parked"
                            ));
                        }
                        Err(e) => log(format!("  Set switch: {label} left as is: {e:#}")),
                    }
                }
                log(format!(
                    "  Set switch: {total} montage(s) changed (skin {tail}, slot {slot})"
                ));
            }
        }

        // Experimental (RS_PRELOAD_CUES): the cues the swap changed sit at the default skin's
        // own cue paths, which the game loads the first time they are triggered, so the first
        // ult of a match loses its cue-bound effects (a second one is fine). Hard-reference
        // them from the hero's blueprints (the default's and the skin's `<id>_ChildBP`, one of
        // which the skin table makes the hero's class) so they load with the hero.
        // RS_PRELOAD_CUES=montage references them from the swap's own montages instead (the
        // ones staged under Animations/, which the hero loads with its ability table);
        // =both does the blueprints and the montages; any other value but 0 is the blueprints.
        let preload = std::env::var("RS_PRELOAD_CUES")
            .map(|v| v.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if options.effects && !matches!(preload.as_str(), "" | "0" | "off" | "false" | "no") {
            let hero4 = &target_id[..4];
            let root = content_dir.join(format!("Marvel/Characters/{hero4}/{target_id}"));
            let mut stack = vec![root];
            let mut cues: Vec<String> = vec![];
            while let Some(dir) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for e in rd.flatten() {
                    let path = e.path();
                    if path.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    let name = e.file_name().to_string_lossy().into_owned();
                    if !path.extension().is_some_and(|x| x == "uasset")
                        || !name.starts_with("Cue_")
                        || name.contains("_Base")
                    {
                        continue;
                    }
                    let Ok(rel) = path.strip_prefix(&content_dir) else {
                        continue;
                    };
                    let rel = rel.with_extension("").to_string_lossy().replace('\\', "/");
                    if rel.contains("/Slots/") {
                        continue;
                    }
                    cues.push(format!("/Game/{rel}"));
                }
            }
            cues.sort();
            log(format!(
                "  Preload cues: {} changed cue(s) to reference",
                cues.len()
            ));
            if !cues.is_empty() && matches!(preload.as_str(), "montage" | "both") {
                let anim =
                    content_dir.join(format!("Marvel/Characters/{hero4}/{target_id}/Animations"));
                let mut stack = vec![anim];
                while let Some(dir) = stack.pop() {
                    let Ok(rd) = std::fs::read_dir(&dir) else {
                        continue;
                    };
                    for e in rd.flatten() {
                        let path = e.path();
                        if path.is_dir() {
                            stack.push(path);
                        } else if path.extension().is_some_and(|x| x == "uasset") {
                            match add_package_imports(&path, &cues) {
                                Ok(n) => log(format!(
                                    "  Preload cues: {n} import(s) added to {}",
                                    e.file_name().to_string_lossy()
                                )),
                                Err(err) => log(format!(
                                    "  Preload cues: {}: {err:#}",
                                    e.file_name().to_string_lossy()
                                )),
                            }
                        }
                    }
                }
            }
            if !cues.is_empty() && preload != "montage" {
                let mut done: HashSet<String> = HashSet::new();
                for id in [target_id.as_str(), source_id.as_str()] {
                    let bp = format!("/Game/Marvel/Characters/{hero4}/{id}/{id}_ChildBP");
                    if !done.insert(bp.clone()) {
                        continue;
                    }
                    let staged = staged_base(&content_dir, &bp).with_extension("uasset");
                    let file = if staged.exists() {
                        staged
                    } else {
                        match game
                            .extract_package(&bp, &work_dir.join("preload"))
                            .and_then(|f| stage(&f, &content_dir, &bp))
                        {
                            Ok(f) => f,
                            Err(e) => {
                                log(format!("  Preload cues: {bp}: {e:#}"));
                                continue;
                            }
                        }
                    };
                    match add_package_imports(&file, &cues) {
                        Ok(n) => log(format!("  Preload cues: {n} import(s) added to {bp}")),
                        Err(e) => log(format!("  Preload cues: {bp}: {e:#}")),
                    }
                }
            }
        }

        // Diagnostic (RS_DUMP=word,word): extract the hero's packages whose path contains one of
        // the words into <work>/dump (with RS_KEEP_WORK the folder stays for inspection).
        if let Ok(words) = std::env::var("RS_DUMP") {
            let words: Vec<String> = words
                .split(',')
                .map(|w| w.trim().to_ascii_lowercase())
                .filter(|w| !w.is_empty())
                .collect();
            let hero4 = &target_id[..4];
            let mut found: Vec<String> =
                game.packages_under(&format!("/Game/Marvel/Characters/{hero4}/"));
            found.extend(
                game.packages_under(&format!("/Game/Marvel/VFX/Particles/Characters/{hero4}/")),
            );
            for p in found {
                let l = p.to_ascii_lowercase();
                if words.iter().any(|w| l.contains(w.as_str())) {
                    match game.extract_package(&p, &work_dir.join("dump")) {
                        Ok(_) => log(format!("  RS_DUMP: {p}")),
                        Err(e) => log(format!("  RS_DUMP: {p} failed: {e:#}")),
                    }
                }
            }
        }

        log("Packing IoStore mod into ~mods (UAssetTool)...".into());
        let [pak, utoc, ucas] = pack(mods_dir, &mod_name, &content_dir)?;
        // Re-convert the packed mod the way repak-gui's "Fix KawaiiPhysics" does. Game build
        // 1.1.4066382 renders custom VFX only from containers written by retoc, not from
        // UAssetTool's. Uses tools/retoc/retoc-rivals-cli.exe when present (RS_RETOC=<exe>
        // picks another one, RS_RETOC=0 turns this off).
        match retoc_exe() {
            Some(exe) => {
                log(format!("Re-packing with retoc ({})...", exe.display()));
                match retoc_repack(&exe, mods_dir, &mod_name) {
                    Ok(()) => log("  Retoc: container rewritten".into()),
                    Err(e) => log(format!("  Retoc failed, keeping the UAssetTool container: {e:#}")),
                }
            }
            None => log(
                "  Retoc not found (tools/retoc/retoc-rivals-cli.exe): custom VFX may need repak-gui's Fix KawaiiPhysics"
                    .into(),
            ),
        }
        // The skin's UI widgets, in a container of their own named after the hero (rewritten
        // by each swap of that hero).
        if crate::walk(&ui_content_dir)
            .iter()
            .any(|f| f.extension().is_some_and(|e| e == "uasset"))
        {
            match pack(mods_dir, &ui_mod_name, &ui_content_dir) {
                Ok(_) => {
                    if let Some(exe) = retoc_exe() {
                        if let Err(e) = retoc_repack(&exe, mods_dir, &ui_mod_name) {
                            log(format!(
                                "  Skin UI: retoc failed, keeping UAssetTool's container: {e:#}"
                            ));
                        }
                    }
                    log(format!("  Skin UI: widgets packed apart in {ui_mod_name}"));
                }
                Err(e) => log(format!("  Skin UI: container failed: {e:#}")),
            }
        }
        // Diagnostic (RS_FX_SCAN): read the packed container back and check that every
        // staged package is really inside it.
        if std::env::var_os("RS_FX_SCAN").is_some() {
            fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
                if let Ok(rd) = std::fs::read_dir(dir) {
                    for e in rd.flatten() {
                        let p = e.path();
                        if p.is_dir() {
                            walk(&p, out);
                        } else {
                            out.push(p);
                        }
                    }
                }
            }
            let mut files = vec![];
            walk(&content_dir, &mut files);
            let mut pkgs: Vec<String> = files
                .iter()
                .filter(|p| p.extension().is_some_and(|e| e == "uasset"))
                .filter_map(|p| p.strip_prefix(&content_dir).ok())
                .map(|r| {
                    format!(
                        "/Game/{}",
                        r.with_extension("").to_string_lossy().replace('\\', "/")
                    )
                })
                .collect();
            pkgs.sort();
            match Game::packed_contains(Path::new(&utoc), &pkgs) {
                Ok(v) => {
                    let found = v.iter().filter(|(_, ok)| *ok).count();
                    log(format!(
                        "  Verify: {found} of {} staged package(s) found in the packed container",
                        v.len()
                    ));
                    for (p, ok) in v.iter().filter(|(p, ok)| {
                        !*ok || p.contains("/Animations/") || p.contains("/Cues/")
                    }) {
                        log(format!(
                            "  Verify {}: {p}",
                            if *ok { "ok     " } else { "MISSING" }
                        ));
                    }
                }
                Err(e) => log(format!(
                    "  Verify: could not read the packed container: {e:#}"
                )),
            }
            // Which game containers hold the packages this mod overrides: an override that
            // also lives in a patch container may lose to it in the game.
            for p in &pkgs {
                log(format!("  Source {p}: {:?}", game.containers_with(p)));
            }
        }
        // The skin's blueprint (body effects, effect colors) can take the default
        // skin's place through the shared skin table; see `write_skin_table`.
        let childbp =
            options.effects && source_id != target_id && index.blueprints.contains(source_id);
        Ok(SwapRecord {
            skin_id: source_id.clone(),
            skin_name: skin.name.clone(),
            mod_name,
            char_id: char_id.clone(),
            pak_path: pak,
            utoc_path: utoc,
            ucas_path: ucas,
            target_skin_id: target_id.clone(),
            meshes: packed,
            childbp,
            mvp: options.mvp,
        })
    })();
    if feature("RS_KEEP_WORK", false) {
        log(format!(
            "  RS_KEEP_WORK: files kept in {}",
            work_dir.display()
        ));
    } else {
        let _ = std::fs::remove_dir_all(work_dir);
    }
    result
}

/// Default-skin packages (animations mostly) whose notifies list a per-skin
/// override for `skin` next to the default asset, with the renames that swap
/// the two: the default entry loads the skin's asset (and the skin's entry the
/// default one). Effects and sounds only when the options ask for them.
fn skin_overrides(
    game: &Game,
    work: &Path,
    skin: &str,
    default: &str,
    options: SwapOptions,
) -> Vec<(String, HashMap<String, String>)> {
    use rayon::prelude::*;
    if skin == default {
        return vec![];
    }
    let prefix = format!("/Game/Marvel/Characters/{}/{default}/", &default[..4]);
    let mut out: Vec<(String, HashMap<String, String>)> = game
        .packages_under(&prefix)
        .par_iter()
        .filter(|package| {
            // Cheap first pass on the zen header: only packages naming something
            // in the skin's folder get the full extraction below.
            let own = format!("/{skin}/");
            game.header_names(package)
                .is_ok_and(|n| n.iter().any(|n| n.contains(&own)))
        })
        .filter_map(|package| {
            let work = work.join(format!("{:?}", std::thread::current().id()));
            let names = names(&game.extract_package(package, &work).ok()?).ok()?;
            let all: HashSet<&String> = names.iter().collect();
            let mut renames = HashMap::new();
            for own in names.iter().filter(|n| n.contains(&format!("/{skin}/"))) {
                let wanted = if own.contains("/Wwise") {
                    options.sounds
                } else if own.contains("/VFX/") {
                    options.effects
                } else {
                    true
                };
                let base = own
                    .replace(&format!("/{skin}/"), &format!("/{default}/"))
                    .replace(skin, default);
                if !wanted || !all.contains(&base) {
                    continue;
                }
                // The object names differ too when they carry the skin id.
                let (own_name, base_name) = (own.rsplit('/').next()?, base.rsplit('/').next()?);
                let mut pairs = vec![(base.clone(), own.clone())];
                if own_name != base_name
                    && all.contains(&own_name.to_string())
                    && all.contains(&base_name.to_string())
                {
                    pairs.push((base_name.to_string(), own_name.to_string()));
                }
                for (a, b) in pairs {
                    renames.insert(b.clone(), a.clone());
                    renames.insert(a, b);
                }
            }
            // Experimental (RS_LVUP_SOUND): a montage that lists the skin's upgraded sounds
            // ("..._lvup_play", played when the upgrade is unlocked) gets the default entry
            // pointed at those instead of the skin's plain ones. A 3-cycle keeps every name
            // in the file unique: default -> upgraded -> plain -> default.
            if options.sounds && std::env::var_os("RS_LVUP_SOUND").is_some() {
                let skin_dir = format!("/{skin}/");
                for l in names.iter().filter(|n| {
                    n.contains(&skin_dir) && n.contains("/Wwise") && n.ends_with("_lvup_play")
                }) {
                    let p = l.replace("_lvup_play", "_play");
                    let a = p
                        .replace(&skin_dir, &format!("/{default}/"))
                        .replace(skin, default);
                    if renames.get(&a) == Some(&p) && renames.get(&p) == Some(&a) {
                        renames.insert(a.clone(), l.clone());
                        renames.insert(l.clone(), p.clone());
                        renames.insert(p.clone(), a.clone());
                        let (ls, ps, a_s) = (
                            l.rsplit('/').next()?.to_string(),
                            p.rsplit('/').next()?.to_string(),
                            a.rsplit('/').next()?.to_string(),
                        );
                        if all.contains(&ls)
                            && all.contains(&ps)
                            && all.contains(&a_s)
                            && renames.get(&a_s) == Some(&ps)
                        {
                            renames.insert(a_s.clone(), ls.clone());
                            renames.insert(ls, ps.clone());
                            renames.insert(ps, a_s);
                        }
                    }
                }
            }
            // A montage that names nothing the default has a namesake for, but carries the skin's
            // unlockable notify set (Magik's demon-form attacks 2 and 4: the default's sounds are
            // numbered differently from the skin's, and the skin's Attack_06/_08 have no default
            // counterpart), is staged unchanged so the set switch can retag its notifies.
            let slot_set = package.contains("/Animations/")
                && names
                    .iter()
                    .any(|n| n.contains(&format!("/{skin}/Slots/UpgradedSkinFX/")));
            (!renames.is_empty() || slot_set).then(|| (package.clone(), renames))
        })
        .collect();
    let _ = std::fs::remove_dir_all(work);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// RS_NS_CONTROL diagnostic switch: "1" (or empty) applies it to every package, any other
/// value only to the packages whose path contains it (e.g. "Cue_Buff", "Alter_MT").
fn ns_control(package: &str) -> bool {
    match std::env::var("RS_NS_CONTROL") {
        Ok(v) => {
            let v = v.trim();
            v.is_empty() || v == "1" || package.contains(v)
        }
        Err(_) => false,
    }
}

/// Replace `pat` by `rep` (same length) in a file when it occurs exactly once; returns the
/// number of occurrences found.
fn patch_unique(path: &Path, pat: &[u8], rep: &[u8]) -> Result<usize> {
    ensure!(pat.len() == rep.len(), "patch length mismatch");
    let mut data = std::fs::read(path)?;
    let hits: Vec<usize> = data
        .windows(pat.len())
        .enumerate()
        .filter(|(_, w)| *w == pat)
        .map(|(i, _)| i)
        .collect();
    if hits.len() == 1 {
        data[hits[0]..hits[0] + pat.len()].copy_from_slice(rep);
        std::fs::write(path, data)?;
    }
    Ok(hits.len())
}

/// RS_SET_SWITCH helper: retag a staged montage's notify sets by patching the export data
/// directly (the properties are unversioned, so the names are not in the file). Every
/// notify's block starts with the fragment bytes 80 03 01 80 03 01 followed by four
/// little-endian i32: a count, SkinID, a zero and SkinSlotID. The set tagged
/// (skin_tail, slot) becomes the default's (1, 0) and the default's own (1, 0) is parked
/// at SkinID 9999 (only when `park`). Values keep their size, so nothing else moves. Returns (retagged,
/// parked); the file is only rewritten when a set was retagged.
fn switch_notify_set(
    uasset: &Path,
    _tmp: &Path,
    skin_tail: i64,
    slot: i64,
    park: bool,
) -> Result<(usize, usize)> {
    const MARK: [u8; 6] = [0x80, 0x03, 0x01, 0x80, 0x03, 0x01];
    let uexp = uasset.with_extension("uexp");
    let mut data = std::fs::read(&uexp).with_context(|| format!("reading {}", uexp.display()))?;
    let rd = |d: &[u8], at: usize| i32::from_le_bytes(d[at..at + 4].try_into().unwrap());
    let (want_skin, want_slot) = (skin_tail as i32, slot as i32);
    // Positions of the first of the four ints of every notify block.
    let mut blocks = vec![];
    let mut i = 0;
    while i + MARK.len() + 16 <= data.len() {
        if data[i..i + MARK.len()] == MARK {
            blocks.push(i + MARK.len());
            i += MARK.len();
        } else {
            i += 1;
        }
    }
    let is = |d: &[u8], p: usize, skin: i32, slot: i32| {
        rd(d, p + 4) == skin && rd(d, p + 8) == 0 && rd(d, p + 12) == slot
    };
    // The unlockable music notifies ("..._lvup_music_play", Gilded Agate's ult music) are
    // serialized without the leading count: their four ints are SkinID, 0, SkinSlotID, 0, i.e.
    // the same fields one int earlier. Only a skin with an unlockable slot has these.
    let is_alt = |d: &[u8], p: usize, skin: i32, slot: i32| {
        slot != 0 && rd(d, p) == skin && rd(d, p + 4) == 0 && rd(d, p + 8) == slot
    };
    let moved_std = blocks
        .iter()
        .filter(|&&p| is(&data, p, want_skin, want_slot))
        .count();
    let moved_alt = blocks
        .iter()
        .filter(|&&p| is_alt(&data, p, want_skin, want_slot))
        .count();
    let moved = moved_std + moved_alt;
    if moved == 0 {
        return Ok((0, 0));
    }
    // Park the default set first, so the retagged ones are not parked as well.
    let mut parked = 0;
    if park {
        for &p in &blocks {
            if is(&data, p, 1, 0) {
                data[p + 4..p + 8].copy_from_slice(&9999i32.to_le_bytes());
                parked += 1;
            } else if moved_alt > 0
                && rd(&data, p) == 1
                && rd(&data, p + 4) == 0
                && rd(&data, p + 8) == 0
            {
                data[p..p + 4].copy_from_slice(&9999i32.to_le_bytes());
                parked += 1;
            }
        }
    }
    for &p in &blocks {
        if is(&data, p, want_skin, want_slot) {
            data[p + 4..p + 8].copy_from_slice(&1i32.to_le_bytes());
            data[p + 12..p + 16].copy_from_slice(&0i32.to_le_bytes());
        } else if is_alt(&data, p, want_skin, want_slot) {
            data[p..p + 4].copy_from_slice(&1i32.to_le_bytes());
            data[p + 8..p + 12].copy_from_slice(&0i32.to_le_bytes());
        }
    }
    std::fs::write(&uexp, data)?;
    Ok((moved, parked))
}

/// Whether moving `package` to `target` would give two entries of its name map the same
/// text. The package path of a cue like `.../Cue_CustomScreenFX_10547102` is stored as
/// `.../Cue_CustomScreenFX` plus an FName number, the same entry its parent import
/// `Cue_CustomScreenFX` uses; once the folder is renamed to the default's, the parent's
/// package (already there under that name) and the renamed path become duplicate names, and
/// the zen conversion then drops the cue's imports (retoc panics on the result).
fn name_collides(game: &Game, work_dir: &Path, package: &str, target: &str) -> Result<bool> {
    let (Some((_, old_base)), Some((new_dir, new_base))) =
        (package.rsplit_once('/'), target.rsplit_once('/'))
    else {
        return Ok(false);
    };
    let (new_head, new_num) = split_fname(new_base);
    if new_num == 0 || split_fname(old_base).1 == 0 {
        return Ok(false);
    }
    let key = format!("{new_dir}/{new_head}");
    let cue = game.extract_package(package, &work_dir.join("extract"))?;
    Ok(names(&cue)?.iter().any(|n| *n == key))
}

/// Stage `package` (a cue) at the default skin's path `target`. When it subclasses the
/// default cue (its names include `target`), the default cue is first copied to
/// `<target>_Base` and the skin's cue points at that copy. Returns whether it re-parented.
fn place_cue(
    game: &Game,
    work_dir: &Path,
    content_dir: &Path,
    package: &str,
    target: &str,
    made: &mut HashSet<String>,
) -> Result<bool> {
    let cue = game.extract_package(package, &work_dir.join("extract"))?;
    let inherits = names(&cue)?.iter().any(|n| n == target);
    let mut renames = HashMap::new();
    // RS_NATIVE_PARENT: the skin's cue replaces the default's with the game's own class as its
    // parent, with no `_Base` copy in between (see `native_parent_plan`).
    if inherits && native_parent_wanted(target) {
        let def = game.extract_package(target, &work_dir.join("extract_default"))?;
        match native_parent_plan(&cue, &def, target) {
            Ok(Ok(plan)) => {
                let dst = stage(&cue, content_dir, target)?;
                let mut r = HashMap::new();
                r.insert(target.to_string(), plan.native_pkg.clone());
                relocate_package(&dst, target, &r)?;
                let report = apply_native_parent(&dst, &plan)?;
                note(&format!("  Native-parent cue {target}: {report}"));
                return Ok(true);
            }
            Ok(Err(why)) => note(&format!("  Native-parent cue {target} skipped: {why}")),
            Err(e) => note(&format!("  Native-parent cue {target} failed: {e}")),
        }
    }
    if inherits {
        let base = format!("{target}_Base");
        if made.insert(base.clone()) {
            let def = game.extract_package(target, &work_dir.join("extract_default"))?;
            stage(&def, content_dir, &base)?;
            let bp = staged_base(content_dir, &base).with_extension("uasset");
            // RS_BASE_NOTAG=1: the `_Base` copy is only a parent; it keeps the default cue's
            // GameplayCue tag, so the game may register it next to the skin's cue and draw
            // the default's effects too (Jeff's giant water decal). Giving it a tag that
            // does not exist leaves a single cue registered for the real tag.
            let mut base_renames = HashMap::new();
            if feature("RS_BASE_NOTAG", false) {
                for n in names(&def)? {
                    if let Some(rest) = n.strip_prefix("GameplayCue.") {
                        base_renames.insert(n.clone(), format!("GameplayCue.RSBase.{rest}"));
                    }
                }
            }
            relocate_package(&bp, &base, &base_renames)?;
            // RS_BASE_DECAL_OFF (on by default): the skin's cue empties the default's decal
            // (SelectRegionDecal, Jeff's water spiral) but the game still draws the parent's
            // one, so the `_Base` copy itself gets a decal of size 0 (and, with
            // RS_BASE_DECAL_MATERIAL=1, no material).
            if feature("RS_BASE_DECAL_OFF", true) {
                let report = clear_decal(&bp, feature("RS_BASE_DECAL_MATERIAL", false))?;
                note(&format!("  Base cue {base}: {report}"));
            }
        }
        renames.insert(target.to_string(), base);
    }
    let dst = stage(&cue, content_dir, target)?;
    relocate_package(&dst, target, &renames)?;
    Ok(inherits)
}

/// `place_cue` for a blueprint whose class is named after its skin
/// (`1054301_Phantom_Phoenix_ChildBP_C`): the game loads the default's class by name from
/// the default's package, so the class (and its default object) take the default's names,
/// and the default blueprint, kept as the parent, takes `_Base` names for its own.
fn place_blueprint(
    game: &Game,
    work_dir: &Path,
    content_dir: &Path,
    package: &str,
    target: &str,
    made: &mut HashSet<String>,
) -> Result<bool> {
    let bp = game.extract_package(package, &work_dir.join("extract"))?;
    let leaf = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let (own, def) = (leaf(package), leaf(target));
    // A target whose name ends in digits (`WBP_Reticle_103321`) is stored as the text
    // `.../WBP_Reticle` plus an FName number; its `_Base` copy keeps that number
    // (`.../WBP_Reticle_Base_103321`) so the parent import's number stays right.
    let (tdir, tname) = target.rsplit_once('/').unwrap_or(("", target));
    let (thead, tnum) = split_fname(tname);
    let (parent_key, parent_new, base) = if tnum != 0 {
        (
            format!("{tdir}/{thead}"),
            format!("{tdir}/{thead}_Base"),
            format!("{tdir}/{thead}_Base_{}", tnum - 1),
        )
    } else {
        (
            target.to_string(),
            format!("{target}_Base"),
            format!("{target}_Base"),
        )
    };
    let inherits = names(&bp)?.iter().any(|n| n == target || *n == parent_key);
    let mut renames = HashMap::new();
    if inherits {
        let base_class = format!("{def}_Base_C");
        let mut base_renames = HashMap::new();
        base_renames.insert(format!("{def}_C"), base_class.clone());
        base_renames.insert(
            format!("Default__{def}_C"),
            format!("Default__{base_class}"),
        );
        if made.insert(base.clone()) {
            let d = game.extract_package(target, &work_dir.join("extract_default"))?;
            stage(&d, content_dir, &base)?;
            let staged = staged_base(content_dir, &base).with_extension("uasset");
            relocate_package(&staged, &base, &base_renames)?;
        }
        renames.insert(parent_key, parent_new);
        renames.extend(base_renames);
    }
    renames.insert(format!("{own}_C"), format!("{def}_C"));
    renames.insert(format!("Default__{own}_C"), format!("Default__{def}_C"));
    let dst = stage(&bp, content_dir, target)?;
    relocate_package(&dst, target, &renames)?;
    Ok(inherits)
}

/// The skin's cues that subclass the default skin's cue at the same path (the ones
/// `swappable_cues` leaves out): (package, default path).
pub fn inheriting_cues(
    game: &Game,
    work: &Path,
    skin: &str,
    default: &str,
) -> Vec<(String, String)> {
    let index = game.skins();
    let (Some(own), Some(defaults)) = (index.cues.get(skin), index.cues.get(default)) else {
        return vec![];
    };
    let mut out: Vec<(String, String)> = own
        .iter()
        .filter_map(|(rel, p)| {
            let target = defaults.get(rel)?;
            let names = names(&game.extract_package(p, work).ok()?).ok()?;
            names.contains(target).then(|| (p.clone(), target.clone()))
        })
        .collect();
    out.sort();
    out
}

/// The skin's cues that can replace the default skin's (package, default path).
/// A skin cue that subclasses (imports) the default cue it would replace is left
/// out: moved onto that path it would inherit from itself.
pub fn swappable_cues(
    game: &Game,
    work: &Path,
    skin: &str,
    default: &str,
) -> Vec<(String, String)> {
    let index = game.skins();
    let (Some(own), Some(defaults)) = (index.cues.get(skin), index.cues.get(default)) else {
        return vec![];
    };
    let mut out: Vec<(String, String)> = own
        .iter()
        .filter_map(|(rel, p)| {
            let target = defaults.get(rel)?;
            let names = names(&game.extract_package(p, work).ok()?).ok()?;
            (!names.contains(target)).then(|| (p.clone(), target.clone()))
        })
        .collect();
    out.sort();
    out
}

/// Pack the staging tree into `{mod_name}_9999999_P` in ~mods with UAssetTool.
/// Returns the (pak, utoc, ucas) paths that were written.
fn pack(mods_dir: &Path, mod_name: &str, content_dir: &Path) -> Result<[String; 3]> {
    for f in crate::walk(content_dir)
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "uasset"))
    {
        spell_out_script_import_numbers(f)?;
    }
    std::fs::create_dir_all(mods_dir)?;
    let files = mod_files(mods_dir, mod_name);
    let out = command(crate::uassettool())
        .arg("create_mod_iostore")
        .arg(mods_dir.join(format!("{mod_name}_9999999_P")))
        .arg(content_dir)
        .output()
        .context("running UAssetTool")?;
    // UAssetTool often exits non-zero on harmless warnings; trust the output files.
    if !files[1].exists() || !files[2].exists() {
        for f in &files {
            let _ = std::fs::remove_file(f);
        }
        bail!(
            "UAssetTool create_mod_iostore failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(files.map(|p| {
        if p.exists() {
            p.to_string_lossy().into_owned()
        } else {
            String::new()
        }
    }))
}

/// A behaviour switch read from the environment: unset gives `default_on`; "0", "off",
/// "false" or "no" turn it off, anything else turns it on.
fn feature(name: &str, default_on: bool) -> bool {
    match std::env::var(name) {
        Ok(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        ),
        Err(_) => default_on,
    }
}

/// The retoc-rivals-cli to re-pack mods with: RS_RETOC (a path, or 0 to disable), else
/// tools/retoc/ next to the swapper.
fn retoc_exe() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("RS_RETOC") {
        if !feature("RS_RETOC", true) || v.is_empty() {
            return None;
        }
        return Some(PathBuf::from(v));
    }
    let exe = crate::tools_dir().join("retoc").join(if cfg!(windows) {
        "retoc-rivals-cli.exe"
    } else {
        "retoc-rivals-cli"
    });
    exe.is_file().then_some(exe)
}

/// USMAP for retoc's KawaiiPhysics porting: RS_RETOC_USMAP, else the newest .usmap beside
/// the CLI. None leaves it to retoc (saved repak-gui config, then a download).
fn retoc_usmap(exe: &Path) -> Option<PathBuf> {
    if let Some(u) = std::env::var_os("RS_RETOC_USMAP") {
        return Some(PathBuf::from(u));
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(exe.parent()?)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "usmap"))
        .collect();
    found.sort();
    found.pop()
}

/// Re-convert a packed mod with retoc-rivals-cli (the tool behind repak-gui's
/// "Fix KawaiiPhysics"): the mod is unpacked to legacy assets and converted to Zen again,
/// which writes a fresh container plus a small stub .pak. The result replaces the
/// mod's three files in ~mods; on any failure the original files stay untouched.
fn retoc_repack(exe: &Path, mods_dir: &Path, mod_name: &str) -> Result<()> {
    ensure!(
        exe.is_file(),
        "retoc-rivals-cli not found: {}",
        exe.display()
    );
    let paks_dir = mods_dir.parent().context("~mods has no parent directory")?;
    let tmp = std::env::temp_dir().join(format!("rs_retoc_{mod_name}"));
    let (inp, out) = (tmp.join("in"), tmp.join("out"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&inp)?;
    std::fs::create_dir_all(&out)?;
    let result = (|| -> Result<()> {
        let files = mod_files(mods_dir, mod_name);
        for f in &files {
            std::fs::copy(f, inp.join(f.file_name().unwrap()))
                .with_context(|| format!("copying {}", f.display()))?;
        }
        let mut cmd = command(exe);
        cmd.arg("pack-dir")
            .arg(&inp)
            .arg("-o")
            .arg(&out)
            .arg("--no-mod-suffix")
            .arg("--kawaii-physics")
            .arg("--game-paks-dir")
            .arg(paks_dir);
        if let Some(usmap) = retoc_usmap(exe) {
            cmd.arg("--kawaii-physics-usmap").arg(usmap);
        }
        let res = cmd.output().context("running retoc-rivals-cli")?;
        let new_files = mod_files(&out, mod_name);
        // Only replace once the whole new container exists and is not empty.
        let ok = new_files[1..]
            .iter()
            .all(|p| std::fs::metadata(p).is_ok_and(|m| m.len() > 0))
            && new_files[0].exists();
        if !ok {
            bail!(
                "retoc-rivals-cli produced no container:\n{}\n{}",
                String::from_utf8_lossy(&res.stdout)
                    .lines()
                    .rev()
                    .take(15)
                    .collect::<Vec<_>>()
                    .join("\n"),
                String::from_utf8_lossy(&res.stderr)
            );
        }
        for (src, dst) in new_files.iter().zip(&files) {
            std::fs::copy(src, dst).with_context(|| format!("writing {}", dst.display()))?;
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

/// The shared skin-table mod: one for every swap, since all heroes share the table.
pub const SKIN_TABLE_MOD: &str = "RivalsSwapper_SkinTable";
const SKIN_TABLE: &str = "/Game/Marvel/Data/DataTable/MarvelHeroSkinTable";

/// Rewrite the skin-table mod for these (default skin, skin) pairs: each default
/// skin's row takes the skin's ChildBP, which holds its body effects and the
/// colors its effects use. Skin ChildBPs subclass the default one, so they
/// can't be moved onto its path; pointing the row at them works instead. The
/// skin's own row gets the default ChildBP (the names are swapped). No pairs:
/// the mod is removed.
pub fn write_skin_table(
    game: &Game,
    work_dir: &Path,
    mods_dir: &Path,
    pairs: &[(String, String)],
) -> Result<usize> {
    let bp = |s: &str| {
        [
            format!("/Game/Marvel/Characters/{}/{s}/{s}_ChildBP", &s[..4]),
            format!("{s}_ChildBP_C"),
        ]
    };
    // The demon/alternate form's ChildBP (1029001_10291_ChildBP) trades places with the skin's
    // too: it carries the skin's hair physics for that form (Magik Amethyst Abyss: the hair was
    // stiff in the demon form without it). In groups of their own so a table without those
    // names still gets the plain ones (RS_FORM_BP=0 turns this off).
    let form = |s: &str| {
        [
            format!(
                "/Game/Marvel/Characters/{}/{s}/{s}_{}1_ChildBP",
                &s[..4],
                &s[..4]
            ),
            format!("{s}_{}1_ChildBP_C", &s[..4]),
        ]
    };
    let form_bp = feature("RS_FORM_BP", true);
    let groups = pairs
        .iter()
        .flat_map(|(default, skin)| {
            let mut v: Vec<Vec<(String, String)>> =
                vec![bp(default).into_iter().zip(bp(skin)).collect()];
            if form_bp {
                v.push(form(default).into_iter().zip(form(skin)).collect());
            }
            v
        })
        .collect();
    let swapped = write_table_mod(
        game,
        work_dir,
        mods_dir,
        SKIN_TABLE_MOD,
        SKIN_TABLE,
        groups,
        &|_, _| {},
    )?;
    write_upgrade_table(game, &work_dir.join("upgrade"), mods_dir, pairs)?;
    Ok(swapped)
}

/// The upgraded-FX table mod (see `write_upgrade_table`).
pub const UPGRADE_TABLE_MOD: &str = "RivalsSwapper_UpgradeFXTable";
const UPGRADE_TABLE: &str = "/Game/Marvel/Data/DataTable/HeroUpgradedSkinFXTable";

/// Experimental (RS_UPGRADE_TABLE=1): the game applies a skin's unlockable ("upgraded") ult
/// effects through `HeroUpgradedSkinFXTable`: each row is one upgrade item (`391018305`) with
/// the skins it applies to (`HeroSkinsMap`: hero -> skin ids, 305/307/308 for Doctor Strange).
/// The game loads the upgrade's cues for the equipped skin ahead of time, so the first ult
/// plays them; the swap only rewrites the default skin's own cues, which the game loads on
/// first use, and that first ult loses its cue-bound effects. Here the swapped skin's id in
/// its row is replaced by the default skin's (1), so the game treats the default skin as
/// having the upgrade. Same-size patch of the row's id array; the row is found by its key.
/// No pairs (or the switch off): the mod is removed.
fn write_upgrade_table(
    game: &Game,
    work_dir: &Path,
    mods_dir: &Path,
    pairs: &[(String, String)],
) -> Result<usize> {
    for f in mod_files(mods_dir, UPGRADE_TABLE_MOD) {
        let _ = std::fs::remove_file(f);
    }
    if pairs.is_empty() || !feature("RS_UPGRADE_TABLE", false) {
        return Ok(0);
    }
    let _ = std::fs::remove_dir_all(work_dir);
    let result = (|| {
        let content_dir = work_dir.join("staging/Marvel/Content");
        let extracted = game.extract_package(UPGRADE_TABLE, &work_dir.join("extract"))?;
        let dst = stage(&extracted, &content_dir, UPGRADE_TABLE)?;
        let original = names(&dst)?;
        let uexp = dst.with_extension("uexp");
        let mut data = std::fs::read(&uexp)?;
        let mut changed = 0;
        for (default, skin) in pairs {
            let (Some(d), Some(s)) = (
                default.get(4..).and_then(|t| t.parse::<i32>().ok()),
                skin.get(4..).and_then(|t| t.parse::<i32>().ok()),
            ) else {
                continue;
            };
            let prefix = format!("39{}", &default[..4]);
            let keys: Vec<&String> = original
                .iter()
                .filter(|n| {
                    n.len() >= 9 && n.starts_with(&prefix) && n.bytes().all(|c| c.is_ascii_digit())
                })
                .collect();
            for key in keys {
                let Some(row) = table_row(&original, &data, key) else {
                    continue;
                };
                let i32_at =
                    |d: &[u8], o: usize| i32::from_le_bytes(d[o..o + 4].try_into().unwrap());
                let mut o = row.start;
                while o + 8 <= row.end {
                    let n = i32_at(&data, o);
                    if (1..=16).contains(&n) && o + 4 + 4 * n as usize <= row.end {
                        let ids: Vec<i32> = (0..n as usize)
                            .map(|k| i32_at(&data, o + 4 + 4 * k))
                            .collect();
                        if ids.iter().all(|v| (1..=999).contains(v))
                            && ids.contains(&s)
                            && !ids.contains(&d)
                        {
                            let k = ids.iter().position(|v| *v == s).unwrap_or(0);
                            let at = o + 4 + 4 * k;
                            data[at..at + 4].copy_from_slice(&d.to_le_bytes());
                            changed += 1;
                            break;
                        }
                    }
                    o += 1;
                }
            }
        }
        if changed == 0 {
            return Ok(0);
        }
        std::fs::write(&uexp, data)?;
        pack(mods_dir, UPGRADE_TABLE_MOD, &content_dir)?;
        Ok(changed)
    })();
    let _ = std::fs::remove_dir_all(work_dir);
    result
}

/// Skins that speak with another skin's voice without having voice lines of their own, as
/// (skin, voice skin); RS_VOICE_FROM="skin=voice,skin=voice" adds to or overrides them.
fn voice_owners() -> HashMap<String, String> {
    let mut owners: HashMap<String, String> = [
        ("1016002", "1016502"),
        ("1016504", "1016502"),
        ("1016003", "1016502"),
        ("1016004", "1016502"),
        ("1016505", "1016502"),
        ("1016506", "1016502"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    if let Ok(v) = std::env::var("RS_VOICE_FROM") {
        for pair in v.split(',') {
            if let Some((a, b)) = pair.split_once('=') {
                owners.insert(a.trim().to_string(), b.trim().to_string());
            }
        }
    }
    owners
}

/// A skin's voice events by line name: `vo_10161004_select_01_play` in
/// `Wwise/.../Characters/1016/1016502/vocal/` is the line `select_01_play`.
fn voice_lines(game: &Game, skin: &str) -> HashMap<String, String> {
    let root = format!(
        "/Game/Marvel/Wwise/Assets/WwiseEvents/Characters/{}/{skin}/",
        &skin[..4]
    );
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut dup: HashSet<String> = HashSet::new();
    for p in game.packages_under(&root) {
        let p = p.to_string();
        if !p[root.len()..].to_ascii_lowercase().starts_with("vocal/") {
            continue;
        }
        let Some(rest) = p.rsplit('/').next().and_then(|n| n.strip_prefix("vo_")) else {
            continue;
        };
        let Some((id, line)) = rest.split_at_checked(8) else {
            continue;
        };
        if !id.bytes().all(|b| b.is_ascii_digit()) || line.is_empty() {
            continue;
        }
        if seen.insert(line.to_string(), p.clone()).is_some() {
            dup.insert(line.to_string());
        }
    }
    seen.retain(|k, _| !dup.contains(k));
    seen
}

/// Voice lines: each skin has a table of its hero's lines (`<skin>_HeroVoice`, one event per
/// line) and the game reads the equipped skin's, so the default skin's table names the default
/// skin's events. Point them at the voice owner's events of the same lines: the skin's own, its
/// base skin's (a recolor) or the skin it speaks with (`voice_owners`). The row ids stay the
/// default's. Returns the owner and the number of lines changed.
fn swap_voice(
    game: &Game,
    work_dir: &Path,
    content_dir: &Path,
    hero: &str,
    skin: &str,
    target: &str,
    base: Option<&str>,
) -> Result<Option<(String, usize)>> {
    let owners = voice_owners();
    let mut candidates = vec![skin.to_string()];
    candidates.extend(base.map(str::to_string));
    candidates.extend(
        candidates
            .iter()
            .filter_map(|c| owners.get(c).cloned())
            .collect::<Vec<_>>(),
    );
    let Some((owner, theirs)) = candidates
        .iter()
        .filter(|c| c.as_str() != target)
        .map(|c| (c.clone(), voice_lines(game, c)))
        .find(|(_, lines)| !lines.is_empty())
    else {
        return Ok(None);
    };
    let ours = voice_lines(game, target);
    let table = format!("/Game/Marvel/Characters/{hero}/{target}/{target}_HeroVoice");
    let extracted = game.extract_package(&table, &work_dir.join("extract"))?;
    let dst = stage(&extracted, content_dir, &table)?;
    let have: HashSet<String> = names(&dst)?.into_iter().collect();
    let object = |p: &str| p.rsplit('/').next().unwrap_or_default().to_string();
    let mut renames = HashMap::new();
    let mut count = 0;
    for (line, theirs_pkg) in &theirs {
        let Some(ours_pkg) = ours.get(line) else {
            continue;
        };
        let (a, b) = (object(ours_pkg), object(theirs_pkg));
        if have.contains(ours_pkg)
            && have.contains(&a)
            && !have.contains(theirs_pkg)
            && !have.contains(&b)
        {
            renames.insert(ours_pkg.clone(), theirs_pkg.clone());
            renames.insert(a, b);
            count += 1;
        }
    }
    if count == 0 {
        for ext in ["uasset", "uexp", "ubulk"] {
            let _ = std::fs::remove_file(dst.with_extension(ext));
        }
        return Ok(None);
    }
    relocate_package(&dst, &table, &renames)?;
    Ok(Some((owner, count)))
}

/// The shared MVP-table mod, like the skin table's.
pub const MVP_TABLE_MOD: &str = "RivalsSwapper_MVPTable";
const MVP_TABLE: &str = "/Game/Marvel/Data/DataTable/UI/HeroSkin/UIHeroMVPTable";

/// What a hero's default MVP plays, in the shared MVP-table mod.
pub enum MvpChoice {
    /// The default MVP's row and this MVP's trade keys: the default MVP id plays
    /// the whole MVP (sequence, stage, final frame). A special MVP's row only has
    /// sequences for the skins it was made for, so the first of `skins` that it
    /// has is relabeled as `default_skin` (else the default skin gets nothing
    /// and the MVP plays black).
    Special {
        default_id: String,
        mvp_id: String,
        default_skin: String,
        skins: Vec<String>,
    },
    /// In the default MVP's row, the default skin's sequence and this skin's
    /// trade places: the default skin plays the skin's version of the MVP.
    SkinVersion {
        default_sequence: String,
        skin_sequence: String,
    },
}

/// Rewrite the MVP-table mod for these choices, or remove it when there are none.
pub fn write_mvp_table(
    game: &Game,
    work_dir: &Path,
    mods_dir: &Path,
    choices: &[MvpChoice],
) -> Result<usize> {
    let object = |p: &str| p.rsplit('/').next().unwrap_or_default().to_string();
    let groups = choices
        .iter()
        .map(|c| match c {
            MvpChoice::Special {
                default_id, mvp_id, ..
            } => vec![(default_id.clone(), mvp_id.clone())],
            MvpChoice::SkinVersion {
                default_sequence: d,
                skin_sequence: s,
            } => {
                vec![(d.clone(), s.clone()), (object(d), object(s))]
            }
        })
        .collect();
    let relabel = |names: &[String], data: &mut [u8]| {
        for c in choices {
            let MvpChoice::Special {
                mvp_id,
                default_skin,
                skins,
                ..
            } = c
            else {
                continue;
            };
            let Some(row) = table_row(names, data, mvp_id) else {
                continue;
            };
            // Same length (skin ids are 7 digits), so the patch is in place.
            let Some((at, len)) = skins.iter().find_map(|s| {
                let pat = fstring(s);
                data[row.clone()]
                    .windows(pat.len())
                    .position(|w| w == pat.as_slice())
                    .map(|i| (row.start + i, pat.len()))
            }) else {
                continue;
            };
            let new = fstring(default_skin);
            if new.len() == len {
                data[at..at + len].copy_from_slice(&new);
            }
        }
    };
    write_table_mod(
        game,
        work_dir,
        mods_dir,
        MVP_TABLE_MOD,
        MVP_TABLE,
        groups,
        &relabel,
    )
}

/// The byte range of the table row keyed `id` in its export data: from the
/// key's name reference to the next row key's (keys are all-digit names of the
/// same length, like MVP or emote ids).
pub(crate) fn table_row(names: &[String], data: &[u8], id: &str) -> Option<std::ops::Range<usize>> {
    let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap()) as usize;
    let is_key = |o: usize| {
        let v = u32_at(o);
        v < names.len()
            && u32_at(o + 4) == 0
            && names[v].len() == id.len()
            && names[v].bytes().all(|c| c.is_ascii_digit())
    };
    let index = names.iter().position(|n| n == id)?;
    let start =
        (0..data.len().checked_sub(8)?).find(|&o| u32_at(o) == index && u32_at(o + 4) == 0)?;
    let end = (start + 8..data.len() - 8)
        .find(|&o| is_key(o))
        .unwrap_or(data.len());
    Some(start..end)
}

/// The shared hero-gallery table mod, like the skin table's.
pub const GALLERY_TABLE_MOD: &str = "RivalsSwapper_GalleryTable";
const GALLERY_TABLE: &str = "/Game/Marvel/Data/DataTable/HeroGallery/UISkinTable";

/// Rewrite the hero-gallery table mod for these (default skin, skin) pairs: the
/// default skin's row takes the skin's show and pose actors (`ShowBP`,
/// `LikeBP`). A skin's MVP sequences bind its own show actor, so an MVP of that
/// skin played on the default skin needs them (else its final shot is empty).
pub fn write_gallery_table(
    game: &Game,
    work_dir: &Path,
    mods_dir: &Path,
    pairs: &[(String, String)],
) -> Result<usize> {
    let actors = |s: &str| {
        let dir = format!("/Game/Marvel/Characters/{}/{s}", &s[..4]);
        ["ShowBP", "LikeBP"]
            .map(|a| [format!("{dir}/{s}_{a}"), format!("{s}_{a}_C")])
            .concat()
    };
    let groups = pairs
        .iter()
        .map(|(default, skin)| actors(default).into_iter().zip(actors(skin)).collect())
        .collect();
    write_table_mod(
        game,
        work_dir,
        mods_dir,
        GALLERY_TABLE_MOD,
        GALLERY_TABLE,
        groups,
        &|_, _| {},
    )
}

/// The lobby emote table mod (shared by all heroes), and the per-hero emote
/// table mods (`<prefix><hero>`).
pub const EMOTE_UI_TABLE_MOD: &str = "RivalsSwapper_EmoteUITable";
const EMOTE_UI_TABLE: &str = "/Game/Marvel/Data/DataTable/UI/HeroSkin/UIHeroEmoteTable";
pub const EMOTE_TABLE_MOD_PREFIX: &str = "RivalsSwapper_Emotes_";

/// Rewrite the emote mods for these (default skin, emote id) choices: in the
/// hero's emote table the default emote (`<default>201`) and the chosen one
/// trade keys, so the default emote plays the chosen one in matches, and so do
/// their rows in the lobby emote table. Mods of heroes without a choice are
/// removed. Returns how many heroes' emotes were swapped.
pub fn write_emote_tables(
    game: &Game,
    work_dir: &Path,
    mods_dir: &Path,
    choices: &[(String, String)],
) -> Result<usize> {
    let wanted: HashSet<String> = choices
        .iter()
        .map(|(d, _)| format!("{EMOTE_TABLE_MOD_PREFIX}{}", &d[..4]))
        .collect();
    for entry in std::fs::read_dir(mods_dir).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let hero = file
            .strip_prefix(EMOTE_TABLE_MOD_PREFIX)
            .and_then(|f| f.split_once('_').map(|(hero, _)| hero));
        if hero.is_some_and(|hero| !wanted.contains(&format!("{EMOTE_TABLE_MOD_PREFIX}{hero}"))) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let mut swapped = 0;
    for (default, emote) in choices {
        let hero = &default[..4];
        let table = format!("/Game/Marvel/Characters/{hero}/{default}/{default}_EmoteResTable");
        let mod_name = format!("{EMOTE_TABLE_MOD_PREFIX}{hero}");
        let groups = vec![vec![(format!("{default}201"), emote.clone())]];
        swapped += write_table_mod(
            game,
            &work_dir.join(hero),
            mods_dir,
            &mod_name,
            &table,
            groups,
            &|_, _| {},
        )?;
    }
    // The lobby table is keyed by emote id + "0" (its animations' id). Its rows
    // also name the skin an emote belongs to (`302`, `1035302`), and the emote
    // wheel grays out a skin's emote unless that skin is worn: the chosen row
    // takes the default skin's instead (same lengths, patched in place).
    let groups = choices
        .iter()
        .map(|(default, emote)| vec![(format!("{default}2010"), format!("{emote}0"))])
        .collect();
    let unlock = |names: &[String], data: &mut [u8]| {
        for (default, emote) in choices {
            let skin = &emote[..7];
            if skin == default || !skin.starts_with(&default[..4]) {
                continue;
            }
            let Some(row) = table_row(names, data, &format!("{emote}0")) else {
                continue;
            };
            for (from, to) in [(skin, default.as_str()), (&skin[4..], &default[4..])] {
                let (from, to) = (fstring(from), fstring(to));
                if let Some(i) = data[row.clone()]
                    .windows(from.len())
                    .position(|w| w == from.as_slice())
                {
                    data[row.start + i..row.start + i + to.len()].copy_from_slice(&to);
                }
            }
        }
    };
    write_table_mod(
        game,
        work_dir,
        mods_dir,
        EMOTE_UI_TABLE_MOD,
        EMOTE_UI_TABLE,
        groups,
        &unlock,
    )?;
    Ok(swapped)
}

/// Rewrite a shared table mod: the game's `table` with each group's name pairs
/// swapped in its name map, so every reference to one name resolves to the other
/// (rows trade keys or fields). A group applies only if all its names are in the
/// table. `patch` then edits the export data in place (given the table's
/// original names). No group applies: the mod is removed. Returns how many
/// groups applied.
fn write_table_mod(
    game: &Game,
    work_dir: &Path,
    mods_dir: &Path,
    mod_name: &str,
    table: &str,
    groups: Vec<Vec<(String, String)>>,
    patch: &dyn Fn(&[String], &mut [u8]),
) -> Result<usize> {
    for f in mod_files(mods_dir, mod_name) {
        let _ = std::fs::remove_file(f);
    }
    if groups.is_empty() {
        return Ok(0);
    }
    let _ = std::fs::remove_dir_all(work_dir);
    let result = (|| {
        let content_dir = work_dir.join("staging/Marvel/Content");
        let extracted = game.extract_package(table, &work_dir.join("extract"))?;
        let dst = stage(&extracted, &content_dir, table)?;
        let original = names(&dst)?;
        let names: HashSet<String> = original.iter().cloned().collect();
        let mut renames = HashMap::new();
        let mut applied = 0;
        for group in groups {
            if !group
                .iter()
                .all(|(a, b)| names.contains(a) && names.contains(b))
            {
                continue;
            }
            applied += 1;
            for (a, b) in group {
                renames.insert(b.clone(), a.clone());
                renames.insert(a, b);
            }
        }
        if applied == 0 {
            return Ok(0);
        }
        relocate_package(&dst, table, &renames)?;
        let uexp = dst.with_extension("uexp");
        let mut data = std::fs::read(&uexp)?;
        patch(&original, &mut data);
        std::fs::write(&uexp, data)?;
        pack(mods_dir, mod_name, &content_dir)?;
        Ok(applied)
    })();
    let _ = std::fs::remove_dir_all(work_dir);
    result
}

/// Folder under `Slots/UpgradedSkinFX/` that holds a skin's unlockable effects. Usually
/// `39<skin>`, but some skins use another id (Psylocke's Fleeting Butterfly: 3910480002).
fn fx_slot_name(game: &Game, hero: &str, skin: &str) -> String {
    let root = format!("/Game/Marvel/Characters/{hero}/{skin}/Slots/UpgradedSkinFX/");
    let mut folders: Vec<String> = game
        .packages_under(&root)
        .into_iter()
        .filter_map(|p| {
            let (folder, _) = p[root.len()..].split_once('/')?;
            Some(folder.to_string())
        })
        .collect();
    folders.sort();
    folders.dedup();
    let usual = format!("39{skin}");
    if folders.is_empty() || folders.contains(&usual) {
        usual
    } else {
        folders.swap_remove(0)
    }
}

/// True when the two names differ by at most one inserted, removed or changed character.
fn within_one_edit(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        match a.len().cmp(&b.len()) {
            std::cmp::Ordering::Greater => i += 1,
            std::cmp::Ordering::Less => j += 1,
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    edits + (a.len() - i) + (b.len() - j) <= 1
}

/// Where a package is staged (without extension). Packages of the MarvelGAS plugin
/// (`/MarvelGAS/...`) go in a folder of their own: UAssetTool names the packed package after
/// the name written in the file, not after where the file is.
fn staged_base(content_dir: &Path, package: &str) -> PathBuf {
    match package.strip_prefix("/MarvelGAS/") {
        Some(rest) => content_dir.join("__MarvelGAS").join(rest),
        None => content_dir.join(package.trim_start_matches("/Game/")),
    }
}

/// Copy an extracted package (.uasset/.uexp/.ubulk) into the staging tree at
/// `target`'s path. Returns the staged .uasset.
fn stage(uasset: &Path, content_dir: &Path, target: &str) -> Result<PathBuf> {
    let dst = staged_base(content_dir, target);
    std::fs::create_dir_all(dst.parent().unwrap())?;
    for ext in ["uasset", "uexp", "ubulk"] {
        let src = uasset.with_extension(ext);
        if src.exists() {
            std::fs::copy(&src, dst.with_extension(ext))?;
        }
    }
    Ok(dst.with_extension("uasset"))
}

pub struct Retexture {
    /// Skin whose mesh the retexture is drawn on.
    pub base_skin: String,
    /// Material slot suffix ("Body", "Equip_01", ...) -> the retexture's MI package.
    pub materials: HashMap<String, String>,
    /// The same for the lobby (menu) model's materials (Materials/Lobby/).
    pub lobby_materials: HashMap<String, String>,
}

/// Read a retexture's ChildBP: the mesh skin it inherits from and the material
/// instances it overrides with.
pub fn retexture_source(
    game: &Game,
    work_dir: &Path,
    char_id: &str,
    skin_id: &str,
) -> Result<Retexture> {
    let index = game.skins();
    ensure!(
        index.blueprints.contains(skin_id),
        "This skin has neither its own mesh nor a skin blueprint, so there's nothing to swap."
    );
    let bp = format!("/Game/Marvel/Characters/{char_id}/{skin_id}/{skin_id}_ChildBP");
    let bp_names = names(&game.extract_package(&bp, &work_dir.join(skin_id))?)?;

    let mi_re = regex::Regex::new(&format!(
        r"^/Game/Marvel/Characters/{char_id}/{skin_id}/(?:.*/)?MI_{skin_id}_(.+)$"
    ))?;
    let materials: HashMap<String, String> = bp_names
        .iter()
        .filter(|n| !n.contains("/Lobby/"))
        .filter_map(|n| Some((mi_re.captures(n)?[1].to_string(), n.clone())))
        .collect();

    // A mesh set directly on the blueprint (e.g. .../1018305/Meshes/SK_1018 + FName number).
    // Lobby materials aren't referenced by the ChildBP; they ship in Materials/Lobby.
    let lobby_materials = index
        .lobby_materials
        .get(skin_id)
        .cloned()
        .unwrap_or_default();
    let mesh_re = regex::Regex::new(&format!(
        r"^/Game/Marvel/Characters/{char_id}/(\d{{7}})/Mesh(?:es)?/"
    ))?;
    if let Some(base) = bp_names
        .iter()
        .filter_map(|n| Some(mesh_re.captures(n)?[1].to_string()))
        .find(|id| *id != skin_id && index.meshes.contains_key(id))
    {
        return Ok(Retexture {
            base_skin: base,
            materials,
            lobby_materials,
        });
    }

    // Otherwise the mesh is inherited. Parents and grandparents are all referenced;
    // the closest is the non-default one, and it may be a retexture itself.
    let parent_re = regex::Regex::new(&format!(
        r"^/Game/Marvel/Characters/{char_id}/(\d{{7}})/(\d{{7}})_ChildBP$"
    ))?;
    let mut parents: Vec<&str> = bp_names
        .iter()
        .filter_map(|n| {
            parent_re
                .captures(n)
                .filter(|m| m[1] == m[2])
                .map(|m| m.get(1).unwrap().as_str())
        })
        .filter(|id| *id != skin_id)
        .collect();
    parents.sort_by_key(|id| id.ends_with("001"));
    for parent in parents {
        if index.meshes.contains_key(parent) {
            return Ok(Retexture {
                base_skin: parent.to_string(),
                materials,
                lobby_materials,
            });
        }
        if index.blueprints.contains(parent) && !work_dir.join(parent).exists() {
            let mut inherited = retexture_source(game, work_dir, char_id, parent)?;
            inherited.materials.extend(materials); // this skin's overrides win
            inherited.lobby_materials.extend(lobby_materials);
            return Ok(inherited);
        }
    }
    bail!("Couldn't find the mesh this retexture is based on.")
}

/// Name-map renames that point a mesh's material imports (both the package path
/// and the object name) at a retexture's materials. Slots match by the part
/// after `MI_[Hero_]{skin id}_` (the mesh may borrow another skin's materials), then by
/// that part without its trailing number ("Body_01" -> "Body") when it's
/// unambiguous. Unmatched slots keep the mesh's material, as in-game.
pub fn material_renames(
    mesh_names: &[String],
    materials: &HashMap<String, String>,
    lobby: bool,
) -> HashMap<String, String> {
    let slot_re = regex::Regex::new(r"^MI_(?:[A-Za-z]+_)?\d{7}_(.+)$").unwrap();
    // "Equip_01" == "Equip01"; loosely, both are "equip".
    let norm = |s: &str| s.to_lowercase().replace('_', "");
    let loose = |s: &str| {
        norm(s)
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .to_string()
    };
    // (package path, object name, slot)
    let slots: Vec<(&String, &str, String)> = mesh_names
        .iter()
        .filter(|n| n.starts_with('/') && n.contains("/Lobby/") == lobby)
        .filter_map(|n| {
            let obj = n.rsplit_once('/')?.1;
            Some((n, obj, slot_re.captures(obj)?[1].to_string()))
        })
        .collect();
    let exact_key = |slot: &str| materials.keys().find(|k| norm(k) == norm(slot));
    // Materials some slot matches exactly aren't offered to the others.
    let exact: HashSet<&str> = slots
        .iter()
        .filter_map(|s| exact_key(&s.2))
        .map(|k| k.as_str())
        .collect();
    let mut renames = HashMap::new();
    for (path, obj, slot) in &slots {
        let target = if let Some(k) = exact_key(slot) {
            Some(k.as_str())
        } else {
            let mut c = materials
                .keys()
                .filter(|k| !exact.contains(k.as_str()) && loose(k) == loose(slot));
            match (c.next(), c.next()) {
                (Some(k), None) => Some(k.as_str()),
                // Last resort for typos in the game's own names ("Boby" for "Body").
                (None, _) => {
                    let mut c = materials.keys().filter(|k| {
                        !exact.contains(k.as_str())
                            && loose(slot).len() >= 4
                            && one_edit_apart(&loose(k), &loose(slot))
                    });
                    match (c.next(), c.next()) {
                        (Some(k), None) => Some(k.as_str()),
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        if let Some(target) = target {
            let new_path = &materials[target];
            renames.insert((*path).clone(), new_path.clone());
            renames.insert(
                obj.to_string(),
                new_path.rsplit('/').next().unwrap_or(new_path).to_string(),
            );
        }
    }
    renames
}

/// Same length with one substitution, or one insertion/deletion.
fn one_edit_apart(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    if long.len() - short.len() > 1 || a == b {
        return false;
    }
    let i = short
        .iter()
        .zip(long.iter())
        .take_while(|(x, y)| x == y)
        .count();
    let skip = if short.len() == long.len() { 1 } else { 0 };
    short[i + skip..] == long[i + 1..]
}

// ---------------------------------------------------------------------------
// relocate_package: move a cooked package to a new path of any length.
// Rewrites FolderName and the package's own name-map entry, then shifts every
// absolute offset in the header and export table. The .uexp/.ubulk need no
// changes (bulk offsets are relative to the .ubulk / BulkDataStartOffset).
// Layout is Marvel Rivals' cooked UE5.3 package (LegacyFileVersion -8).
// ---------------------------------------------------------------------------

const OFFSET_FIELDS: [&str; 13] = [
    "NameOffset",
    "SoftObjectPathsOffset",
    "GatherableOffset",
    "ExportOffset",
    "ImportOffset",
    "DependsOffset",
    "SoftPackageRefOffset",
    "SearchableNamesOffset",
    "ThumbnailTableOffset",
    "AssetRegistryDataOffset",
    "WorldTileInfoOffset",
    "PreloadDepOffset",
    "DataResourceOffset",
];

fn i32_at(d: &[u8], o: usize) -> Result<i32> {
    Ok(i32::from_le_bytes(
        d.get(o..o + 4).context("package truncated")?.try_into()?,
    ))
}
fn i64_at(d: &[u8], o: usize) -> Result<i64> {
    Ok(i64::from_le_bytes(
        d.get(o..o + 8).context("package truncated")?.try_into()?,
    ))
}
fn fstring_size(d: &[u8], o: usize) -> Result<usize> {
    let n = i32_at(d, o)?;
    Ok(4 + if n >= 0 {
        n as usize
    } else {
        n.unsigned_abs() as usize * 2
    })
}
pub(crate) fn fstring(s: &str) -> Vec<u8> {
    let mut v = ((s.len() + 1) as i32).to_le_bytes().to_vec();
    v.extend(s.as_bytes());
    v.push(0);
    v
}

/// Byte positions of the summary fields (not their values).
fn summary_positions(d: &[u8]) -> Result<HashMap<&'static str, usize>> {
    ensure!(i32_at(d, 4)? == -8, "unexpected package version");
    let mut pos = HashMap::new();
    let mut o = 24;
    o += 4 + usize::try_from(i32_at(d, o)?)? * 20; // custom versions
    pos.insert("TotalHeaderSize", o);
    o += 4;
    pos.insert("FolderName", o);
    o += fstring_size(d, o)?;
    o += 4; // PackageFlags
    for name in [
        "NameCount",
        "NameOffset",
        "SoftObjectPathsCount",
        "SoftObjectPathsOffset",
        "GatherableCount",
        "GatherableOffset",
        "ExportCount",
        "ExportOffset",
        "ImportCount",
        "ImportOffset",
        "DependsOffset",
        "SoftPackageRefCount",
        "SoftPackageRefOffset",
        "SearchableNamesOffset",
        "ThumbnailTableOffset",
    ] {
        pos.insert(name, o);
        o += 4;
    }
    o += 16; // Guid
    o += 4 + usize::try_from(i32_at(d, o)?)? * 8; // Generations
    for _ in 0..2 {
        // SavedByEngineVersion, CompatibleWithEngineVersion
        o += 10;
        o += fstring_size(d, o)?;
    }
    o += 16; // CompressionFlags, CompressedChunks, PackageSource, AdditionalPackagesToCook
    pos.insert("AssetRegistryDataOffset", o);
    o += 4;
    pos.insert("BulkDataStartOffset", o);
    o += 8;
    pos.insert("WorldTileInfoOffset", o);
    o += 4;
    o += 4 + usize::try_from(i32_at(d, o)?)? * 4; // ChunkIDs
    o += 4; // PreloadDependencyCount
    pos.insert("PreloadDepOffset", o);
    o += 4;
    o += 4 + 8; // NamesReferencedFromExportDataCount, PayloadTocOffset
    pos.insert("DataResourceOffset", o);
    o += 4;
    ensure!(
        o as i64 == i32_at(d, pos["NameOffset"])? as i64,
        "Unexpected package summary layout"
    );
    Ok(pos)
}

/// Name-map entries as (name, start, end); `end` is past the 4-byte hash.
fn name_entries(raw: &[u8], pos: &HashMap<&str, usize>) -> Result<Vec<(String, usize, usize)>> {
    let mut p = i32_at(raw, pos["NameOffset"])? as usize;
    let mut out = vec![];
    for _ in 0..i32_at(raw, pos["NameCount"])? {
        let len = i32_at(raw, p)?;
        let end = p + fstring_size(raw, p)? + 4;
        let name = if len > 0 {
            String::from_utf8_lossy(
                raw.get(p + 4..p + 3 + len as usize)
                    .context("package truncated")?,
            )
            .into_owned()
        } else {
            String::new() // UTF-16 names never hold the ASCII paths we rewrite
        };
        out.push((name, p, end));
        p = end;
    }
    Ok(out)
}
/// Heroes whose skin weapons are left as the default's. Deadpool (1057): the skin's
/// katanas and pistols have more material slots than the default weapons and the
/// materials can't be paired by name or folder, so the swapped weapons render with
/// wrong textures. `RS_FORCE_WEAPONS=1` overrides this for testing.
const WEAPON_SWAP_BLOCKLIST: &[&str] = &["1057"];

fn weapon_dir(pkg: &str) -> String {
    let l = pkg.to_ascii_lowercase();
    l.split("/weapons/")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or("")
        .to_string()
}
/// ".../Weapons/Turret/Materials/MI_x" -> ".../weapons/turret_1p/materials/mi_x": the
/// lowercased package of the first-person twin, as keyed in `SkinIndex::weapon_mats_1p`.
fn first_person_key(pkg: &str) -> Option<String> {
    let lower = pkg.to_ascii_lowercase();
    let at = lower.find("/weapons/")? + "/weapons/".len();
    let (dir, rest) = lower[at..].split_once('/')?;
    Some(format!("{}{}_1p/{}", &lower[..at], dir, rest))
}

fn mi_key(slot: &str) -> String {
    let mut s = slot
        .to_ascii_lowercase()
        .replace('_', "")
        .replace("weapon", "");
    while s.ends_with(|c: char| c.is_ascii_digit()) {
        s.pop();
    }
    s
}

/// "MI_1014301_Shotgun_Weapon_02" -> "Shotgun_Weapon_02": the part after the 7-digit skin id.
fn mi_slot(short: &str) -> Option<String> {
    let parts: Vec<&str> = short.strip_prefix("MI_")?.split('_').collect();
    let k = parts
        .iter()
        .position(|p| p.len() == 7 && p.bytes().all(|b| b.is_ascii_digit()))?;
    let slot = parts[k + 1..].join("_");
    (!slot.is_empty()).then_some(slot)
}

/// Reads a mesh's material slot order from its serialized `SkeletalMaterials` array
/// (an i32 count, then per slot: material import index, slot-name FName, UV channel
/// info), which is the real slot order; the import table's order is not. `imports` holds
/// (class-name index, object-name index, object-name number) per import. Returns the
/// `MI_...` names in slot order. A strict pass checks the expected slot layout; a
/// relaxed one accepts any entry size that holds the same material references.
fn scan_material_slots(
    data: &[u8],
    imports: &[(usize, usize, i32)],
    names: &[String],
) -> Option<Vec<String>> {
    let int = |p: usize| -> Option<i32> {
        data.get(p..p + 4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let mi_name = |imp: &(usize, usize, i32)| -> Option<String> {
        let (class, object) = (names.get(imp.0)?, names.get(imp.1)?);
        (class.starts_with("MaterialInstance") && object.starts_with("MI_")).then(|| {
            if imp.2 > 0 {
                format!("{object}_{}", imp.2 - 1)
            } else {
                object.clone()
            }
        })
    };
    for strict in [true, false] {
        let strides: Vec<usize> = if strict {
            vec![36, 32, 30, 28]
        } else {
            (20..=64).collect()
        };
        for p in 0..data.len().saturating_sub(4) {
            let Some(n) = int(p).filter(|n| (2..=12).contains(n)) else {
                continue;
            };
            let n = n as usize;
            for &stride in &strides {
                let mut found: Vec<String> = Vec::with_capacity(n);
                let mut refs: Vec<i32> = Vec::with_capacity(n);
                for k in 0..n {
                    let q = p + 4 + k * stride;
                    let Some(pidx) = int(q).filter(|v| *v < 0) else {
                        break;
                    };
                    let Some(imp) = imports.get((-(pidx as i64) - 1) as usize) else {
                        break;
                    };
                    let Some(m) = mi_name(imp) else { break };
                    if refs.contains(&pidx) {
                        break;
                    }
                    if strict {
                        let name_ok =
                            int(q + 4).is_some_and(|v| v >= 0 && (v as usize) < names.len());
                        if !name_ok || !int(q + 8).is_some_and(|v| v >= 0) {
                            break;
                        }
                    }
                    refs.push(pidx);
                    found.push(m);
                }
                if found.len() == n {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Debug text for a mesh whose slot order couldn't be read: where its material
/// references sit in the export data and the bytes around them.
fn slot_debug(uasset: &Path) -> String {
    let run = || -> Result<String> {
        let raw = std::fs::read(uasset)?;
        let pos = summary_positions(&raw)?;
        let names: Vec<String> = name_entries(&raw, &pos)?.into_iter().map(|e| e.0).collect();
        let import_offset = i32_at(&raw, pos["ImportOffset"])? as usize;
        let import_count = i32_at(&raw, pos["ImportCount"])? as usize;
        let mut mi: Vec<(usize, i32)> = vec![];
        for i in 0..import_count {
            let at = import_offset + i * 32;
            let class = names.get(i32_at(&raw, at + 8)? as usize);
            let object = names.get(i32_at(&raw, at + 20)? as usize);
            if class.is_some_and(|c| c.starts_with("MaterialInstance"))
                && object.is_some_and(|o| o.starts_with("MI_"))
            {
                mi.push((i, -(i as i32) - 1));
            }
        }
        let exp = std::fs::read(uasset.with_extension("uexp")).ok();
        let mut out = format!(
            "uexp {} bytes; imports {import_count}; MI imports {:?}",
            exp.as_ref().map_or(-1, |e| e.len() as i64),
            mi.iter().map(|m| m.0).collect::<Vec<_>>()
        );
        if let Some(e) = &exp {
            let int = |p: usize| {
                e.get(p..p + 4)
                    .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            };
            let mut shown = 0;
            for p in 0..e.len().saturating_sub(4) {
                let Some(v) = int(p) else { break };
                if !mi.iter().any(|m| m.1 == v) {
                    continue;
                }
                // Another, different MI reference 20..=64 bytes later: part of the slot list.
                let next = (20..=64)
                    .find(|d| int(p + d).is_some_and(|w| w != v && mi.iter().any(|m| m.1 == w)));
                if let Some(d) = next {
                    let hex: Vec<String> = e[p.saturating_sub(8)..(p + d + 8).min(e.len())]
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    out += &format!("\n      @{p} stride~{d}: {}", hex.join(" "));
                    shown += 1;
                    if shown >= 3 {
                        break;
                    }
                }
            }
        }
        Ok(out)
    };
    run().unwrap_or_else(|e| format!("debug failed: {e}"))
}

/// Slot suffixes of a mesh's materials, in slot order, and how they were read.
fn mi_slots(uasset: &Path) -> Result<(Vec<String>, &'static str)> {
    let raw = std::fs::read(uasset)?;
    let pos = summary_positions(&raw)?;
    let names: Vec<String> = name_entries(&raw, &pos)?.into_iter().map(|e| e.0).collect();
    let import_offset = i32_at(&raw, pos["ImportOffset"])? as usize;
    let import_count = i32_at(&raw, pos["ImportCount"])? as usize;
    let mut imports = vec![];
    for i in 0..import_count {
        // 32-byte imports: ClassPackage, ClassName, OuterIndex, ObjectName (FNames + number).
        let at = import_offset + i * 32;
        imports.push((
            i32_at(&raw, at + 8)? as usize,
            i32_at(&raw, at + 20)? as usize,
            i32_at(&raw, at + 24)?,
        ));
    }
    let slots = |v: Vec<String>| v.iter().filter_map(|n| mi_slot(n)).collect::<Vec<_>>();
    if let Ok(exp) = std::fs::read(uasset.with_extension("uexp")) {
        if let Some(order) = scan_material_slots(&exp, &imports, &names) {
            return Ok((slots(order), "slots"));
        }
    }
    // Fallback: import-table order (not reliable, but better than nothing).
    let order = imports
        .iter()
        .filter_map(|&(c, o, n)| {
            let (class, object) = (names.get(c)?, names.get(o)?);
            (class.starts_with("MaterialInstance") && object.starts_with("MI_")).then(|| {
                if n > 0 {
                    format!("{object}_{}", n - 1)
                } else {
                    object.clone()
                }
            })
        })
        .collect();
    Ok((slots(order), "imports"))
}

fn mi_count(names: &[String]) -> usize {
    names
        .iter()
        .filter(|n| {
            n.starts_with('/') && n.rsplit('/').next().is_some_and(|o| o.starts_with("MI_"))
        })
        .count()
}
/// The package's name map.
pub fn names(uasset: &Path) -> Result<Vec<String>> {
    let raw = std::fs::read(uasset)?;
    Ok(name_entries(&raw, &summary_positions(&raw)?)?
        .into_iter()
        .map(|(n, ..)| n)
        .collect())
}

/// "SK_1048_1048309" -> ("SK_1048", 1048310): UE's FName split. Numbers with a
/// leading zero aren't split.
fn split_fname(name: &str) -> (&str, i32) {
    match name.rsplit_once('_') {
        Some((head, n))
            if !n.is_empty()
                && n.bytes().all(|b| b.is_ascii_digit())
                && !(n.len() > 1 && n.starts_with('0')) =>
        {
            match n.parse::<i32>() {
                Ok(n) => (head, n + 1),
                Err(_) => (name, 0),
            }
        }
        _ => (name, 0),
    }
}

/// Returns the old package path. `renames` rewrites other name-map entries
/// (e.g. material import paths) in the same pass.
pub fn relocate_package(
    uasset: &Path,
    new_package_path: &str,
    renames: &HashMap<String, String>,
) -> Result<String> {
    let raw = std::fs::read(uasset)?;
    let pos = summary_positions(&raw)?;
    let read = |f: &str| i32_at(&raw, pos[f]);
    let name_offset = read("NameOffset")? as usize;
    let export_count = read("ExportCount")? as usize;
    let export_offset = read("ExportOffset")? as i64;

    let folder = pos["FolderName"];
    let folder_len = read("FolderName")?;
    ensure!(folder_len > 0, "FolderName missing or not ASCII");
    let old_folder_end = folder + 4 + folder_len as usize;
    let old_path = String::from_utf8(raw[folder + 4..old_folder_end - 1].to_vec())?;
    let (old_dir, old_base) = old_path.rsplit_once('/').context("bad FolderName")?;
    let (new_dir, new_base) = new_package_path
        .rsplit_once('/')
        .context("bad package path")?;

    // Names like SK_1048_1048309 are stored as "SK_1048" plus FName number
    // 1048310; the package path likewise as ".../SK_1048" plus that number.
    let (old_head, old_num) = split_fname(old_base);
    let (new_head, new_num) = split_fname(new_base);
    let mut renames = renames.clone();
    renames.insert(old_path.clone(), new_package_path.to_string());
    renames.insert(
        format!("{old_dir}/{old_head}"),
        format!("{new_dir}/{new_head}"),
    );
    if old_head != new_head {
        renames.insert(old_head.to_string(), new_head.to_string()); // the main object's name
    }

    let mut new_map = vec![];
    let entries = name_entries(&raw, &pos)?;
    let head_index = entries.iter().position(|(n, ..)| n == old_head);
    for (name, start, end) in &entries {
        let new_name = renames.get(name).cloned();
        match new_name {
            Some(n) => {
                new_map.extend(fstring(&n));
                new_map.extend(&raw[end - 4..*end]); // keep original hash
            }
            None => new_map.extend(&raw[*start..*end]),
        }
    }
    let names_end = entries.last().map_or(name_offset, |e| e.2);

    let new_folder = fstring(new_package_path);
    let d_folder = new_folder.len() as i64 - (old_folder_end - folder) as i64;
    let d_total = d_folder + new_map.len() as i64 - (names_end - name_offset) as i64;

    let mut buf = raw[..folder].to_vec();
    buf.extend(&new_folder);
    buf.extend(&raw[old_folder_end..name_offset]);
    buf.extend(&new_map);
    buf.extend(&raw[names_end..]);

    let shifted = |v: i64| match v {
        v if v <= 0 => v,
        v if v >= names_end as i64 => v + d_total,
        v if v >= name_offset as i64 => v + d_folder,
        v => v,
    };
    let at = |p: usize| {
        if p < folder {
            p
        } else {
            (p as i64 + d_folder) as usize
        }
    };
    let put_i32 = |buf: &mut Vec<u8>, p: usize, v: i64| {
        buf[p..p + 4].copy_from_slice(&(v as i32).to_le_bytes())
    };
    let put_i64 =
        |buf: &mut Vec<u8>, p: usize, v: i64| buf[p..p + 8].copy_from_slice(&v.to_le_bytes());

    for field in OFFSET_FIELDS {
        put_i32(&mut buf, at(pos[field]), shifted(read(field)? as i64));
    }
    put_i32(
        &mut buf,
        pos["TotalHeaderSize"],
        read("TotalHeaderSize")? as i64 + d_total,
    );
    put_i64(
        &mut buf,
        at(pos["BulkDataStartOffset"]),
        i64_at(&raw, pos["BulkDataStartOffset"])? + d_total,
    );

    // Export table entries are 96 bytes; ObjectName (name index, number) sits at
    // +0x10 and SerialOffset (int64) at +0x24. Renaming the main object to the
    // new package's name only changes the number (or the head entry above).
    let new_export_offset = shifted(export_offset) as usize;
    for i in 0..export_count {
        let e = new_export_offset + i * 96;
        let v = i64_at(&buf, e + 0x24)?;
        put_i64(&mut buf, e + 0x24, v + d_total);
        if Some(i32_at(&buf, e + 0x10)? as usize) == head_index
            && i32_at(&buf, e + 0x14)? == old_num
        {
            put_i32(&mut buf, e + 0x14, new_num as i64);
        }
    }

    std::fs::write(uasset, buf)?;
    Ok(old_path)
}

/// Give script imports with a numbered name (NetEase's Python classes, like
/// `PyAbility_103521.PyCue_HitImpact_10352101`, stored as `PyCue_HitImpact` +
/// number) an explicit name of their own. UAssetTool drops FName numbers when it
/// hashes script imports, which points them at classes that don't exist and
/// crashes the game while loading; with the number spelled out the hash is right.
/// Returns how many names were spelled out.
pub fn spell_out_script_import_numbers(uasset: &Path) -> Result<usize> {
    let raw = std::fs::read(uasset)?;
    let pos = summary_positions(&raw)?;
    let read = |f: &str| i32_at(&raw, pos[f]);
    let entries = name_entries(&raw, &pos)?;
    let names: Vec<&str> = entries.iter().map(|e| e.0.as_str()).collect();
    let (import_offset, import_count) = (
        read("ImportOffset")? as usize,
        read("ImportCount")? as usize,
    );
    // Import entries are 32 bytes: ClassPackage, ClassName (FNames), OuterIndex,
    // ObjectName (FName), bImportOptional.
    let import = |i: usize| import_offset + i * 32;
    let root_name = |mut i: usize| -> Result<usize> {
        for _ in 0..import_count {
            let outer = i32_at(&raw, import(i) + 16)?;
            if outer >= 0 {
                break;
            }
            i = (-outer - 1) as usize;
        }
        Ok(i32_at(&raw, import(i) + 20)? as usize)
    };
    let mut added: Vec<String> = vec![];
    let mut patches = vec![]; // (byte offset of an FName, index into names + added)
    for i in 0..import_count {
        if !names
            .get(root_name(i)?)
            .is_some_and(|n| n.starts_with("/Script/"))
        {
            continue;
        }
        for field in [0, 8, 20] {
            let at = import(i) + field;
            let (index, number) = (i32_at(&raw, at)? as usize, i32_at(&raw, at + 4)?);
            if number == 0 {
                continue;
            }
            let full = format!("{}_{}", names[index], number - 1);
            let slot = match added.iter().position(|n| *n == full) {
                Some(k) => names.len() + k,
                None => {
                    added.push(full);
                    names.len() + added.len() - 1
                }
            };
            patches.push((at, slot));
        }
    }
    if added.is_empty() {
        return Ok(0);
    }

    // Append the names after the name map and shift everything behind it.
    let names_end = entries.last().map_or(read("NameOffset")? as usize, |e| e.2);
    let mut new_names = vec![];
    for n in &added {
        new_names.extend(fstring(n));
        new_names.extend([0u8; 4]); // hash; the packer recomputes name hashes
    }
    let delta = new_names.len() as i64;
    let mut buf = raw[..names_end].to_vec();
    buf.extend(&new_names);
    buf.extend(&raw[names_end..]);
    let put_i32 = |buf: &mut Vec<u8>, p: usize, v: i64| {
        buf[p..p + 4].copy_from_slice(&(v as i32).to_le_bytes())
    };
    let put_i64 =
        |buf: &mut Vec<u8>, p: usize, v: i64| buf[p..p + 8].copy_from_slice(&v.to_le_bytes());
    let shifted = |v: i64| if v >= names_end as i64 { v + delta } else { v };
    for field in OFFSET_FIELDS {
        put_i32(&mut buf, pos[field], shifted(read(field)? as i64));
    }
    put_i32(
        &mut buf,
        pos["NameCount"],
        read("NameCount")? as i64 + added.len() as i64,
    );
    put_i32(
        &mut buf,
        pos["TotalHeaderSize"],
        read("TotalHeaderSize")? as i64 + delta,
    );
    put_i64(
        &mut buf,
        pos["BulkDataStartOffset"],
        i64_at(&raw, pos["BulkDataStartOffset"])? + delta,
    );
    let export_offset = shifted(read("ExportOffset")? as i64) as usize;
    for i in 0..read("ExportCount")? as usize {
        let e = export_offset + i * 96 + 0x24; // SerialOffset
        let v = i64_at(&buf, e)?;
        put_i64(&mut buf, e, v + delta);
    }
    for (at, slot) in patches {
        let at = shifted(at as i64) as usize;
        put_i32(&mut buf, at, slot as i64);
        put_i32(&mut buf, at + 4, 0);
    }
    std::fs::write(uasset, buf)?;
    Ok(added.len())
}

// ---------------------------------------------------------------------------
// copy_absolute_rotation: a skin's cue can set a flag on its Niagara component that
// the default's does not (the Morning Dew ult floor has bAbsoluteRotation: the flower
// stays put instead of turning with the character). The NS swap only renames the systems
// in the default's cue, so the flag is lost. Cooked properties are "unversioned": a
// header of (skip, count) fragments lists which schema indices are present, and the
// values follow in index order. A boolean that is true is one byte (1); it sits right
// before the value of the last property (the AssetUserData array, the same bytes in both
// cues). So setting it is two edits to the component template: add its index to the
// fragments and insert that byte, then grow the export by the difference.
// ---------------------------------------------------------------------------

/// Schema indices listed by an unversioned property header at `o`, and its length.
fn header_indices(u: &[u8], mut o: usize) -> Result<(Vec<u32>, usize)> {
    let start = o;
    let (mut at, mut vals) = (0u32, vec![]);
    loop {
        let v = u16::from_le_bytes(u.get(o..o + 2).context("package truncated")?.try_into()?);
        o += 2;
        ensure!(v & 0x80 == 0, "property header has a zero mask");
        at += u32::from(v & 0x7f);
        let n = u32::from(v >> 9);
        vals.extend(at..at + n);
        at += n;
        if v & 0x100 != 0 {
            break;
        }
    }
    Ok((vals, o - start))
}

fn header_bytes(vals: &[u32]) -> Vec<u8> {
    let mut runs: Vec<(u32, u32)> = vec![];
    for &v in vals {
        match runs.last_mut() {
            Some(r) if r.0 + r.1 == v && r.1 < 127 => r.1 += 1,
            _ => runs.push((v, 1)),
        }
    }
    let mut frags: Vec<(u32, u32)> = vec![];
    let mut at = 0;
    for (start, n) in runs {
        let mut gap = start - at;
        while gap > 127 {
            frags.push((127, 0));
            gap -= 127;
        }
        frags.push((gap, n));
        at = start + n;
    }
    let last = frags.len() - 1;
    let mut out = vec![];
    for (k, (skip, n)) in frags.into_iter().enumerate() {
        let v = skip | (n << 9) | if k == last { 0x100 } else { 0 };
        out.extend((v as u16).to_le_bytes());
    }
    out
}

/// (name#number, SerialSize, SerialOffset) of every export of a cooked package.
fn export_list(raw: &[u8], pos: &HashMap<&str, usize>) -> Result<Vec<(String, i64, i64)>> {
    let names = name_entries(raw, pos)?;
    let first = i32_at(raw, pos["ExportOffset"])? as usize;
    let mut out = vec![];
    for i in 0..i32_at(raw, pos["ExportCount"])? as usize {
        let e = first + i * 96;
        let name = names
            .get(i32_at(raw, e + 0x10)? as usize)
            .map(|n| n.0.clone())
            .context("bad export name")?;
        out.push((
            format!("{name}#{}", i32_at(raw, e + 0x14)?),
            i64_at(raw, e + 0x1c)?,
            i64_at(raw, e + 0x24)?,
        ));
    }
    Ok(out)
}

/// Adds `name` to a package's name map when it is not there; returns its index. Moves the
/// header offsets behind the name map like `relocate_package` does.
fn ensure_name(path: &Path, name: &str) -> Result<usize> {
    let raw = std::fs::read(path)?;
    let pos = summary_positions(&raw)?;
    let entries = name_entries(&raw, &pos)?;
    if let Some(i) = entries.iter().position(|e| e.0 == name) {
        return Ok(i);
    }
    let names_end = match entries.last() {
        Some(e) => e.2,
        None => i32_at(&raw, pos["NameOffset"])? as usize,
    };
    let mut add = fstring(name);
    add.extend([0u8; 4]); // hash; the packer recomputes name hashes
    let delta = add.len() as i64;
    let mut buf = raw[..names_end].to_vec();
    buf.extend(&add);
    buf.extend(&raw[names_end..]);
    let shifted = |v: i64| if v >= names_end as i64 { v + delta } else { v };
    let put_i32 = |buf: &mut Vec<u8>, p: usize, v: i64| {
        buf[p..p + 4].copy_from_slice(&(v as i32).to_le_bytes())
    };
    let put_i64 =
        |buf: &mut Vec<u8>, p: usize, v: i64| buf[p..p + 8].copy_from_slice(&v.to_le_bytes());
    for field in OFFSET_FIELDS {
        put_i32(
            &mut buf,
            pos[field],
            shifted(i32_at(&raw, pos[field])? as i64),
        );
    }
    put_i32(&mut buf, pos["NameCount"], entries.len() as i64 + 1);
    put_i32(
        &mut buf,
        pos["TotalHeaderSize"],
        i32_at(&raw, pos["TotalHeaderSize"])? as i64 + delta,
    );
    put_i64(
        &mut buf,
        pos["BulkDataStartOffset"],
        i64_at(&raw, pos["BulkDataStartOffset"])? + delta,
    );
    let export_offset = shifted(i32_at(&raw, pos["ExportOffset"])? as i64) as usize;
    for i in 0..i32_at(&raw, pos["ExportCount"])? as usize {
        let e = export_offset + i * 96 + 0x24; // SerialOffset
        let v = i64_at(&buf, e)?;
        put_i64(&mut buf, e, v + delta);
    }
    std::fs::write(path, buf)?;
    Ok(entries.len())
}

/// Hard-references packages from `uasset`: for each one a package import plus an import of its
/// blueprint class (`<leaf>_C`), appended to the import table. The loader then treats them as
/// dependencies of this package and loads them with it, instead of on first use. Names are
/// appended to the name map first; sizes and offsets behind the insertion points are shifted.
/// Packages already imported, or with a name the engine would split into text and number, are
/// skipped. Returns how many were added.
fn add_package_imports(uasset: &Path, packages: &[String]) -> Result<usize> {
    let leaf = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let wanted: Vec<&String> = packages
        .iter()
        .filter(|p| {
            split_name_number(&leaf(p)).is_none()
                && split_name_number(&format!("{}_C", leaf(p))).is_none()
        })
        .collect();
    if wanted.is_empty() {
        return Ok(0);
    }
    let mut idx: HashMap<String, usize> = HashMap::new();
    for n in [
        "/Script/CoreUObject",
        "Package",
        "/Script/Engine",
        "BlueprintGeneratedClass",
    ] {
        idx.insert(n.to_string(), ensure_name(uasset, n)?);
    }
    for p in &wanted {
        idx.insert((*p).clone(), ensure_name(uasset, p)?);
        let class = format!("{}_C", leaf(p));
        idx.insert(class.clone(), ensure_name(uasset, &class)?);
    }

    let raw = std::fs::read(uasset)?;
    let pos = summary_positions(&raw)?;
    let (import_offset, import_count) = (
        i32_at(&raw, pos["ImportOffset"])? as usize,
        i32_at(&raw, pos["ImportCount"])? as usize,
    );
    // Package imports that are already there (ObjectName at +20, no outer).
    let mut have: HashSet<usize> = HashSet::new();
    for i in 0..import_count {
        let e = import_offset + i * 32;
        if i32_at(&raw, e + 16)? == 0 {
            have.insert(i32_at(&raw, e + 20)? as usize);
        }
    }
    let fname = |out: &mut Vec<u8>, index: usize| {
        out.extend((index as u32).to_le_bytes());
        out.extend(0u32.to_le_bytes());
    };
    let mut add: Vec<u8> = vec![];
    let mut added = 0usize;
    for p in wanted {
        if have.contains(&idx[p.as_str()]) {
            continue;
        }
        let package_import = import_count + 2 * added;
        // Package import: ClassPackage, ClassName, OuterIndex, ObjectName, bImportOptional.
        fname(&mut add, idx["/Script/CoreUObject"]);
        fname(&mut add, idx["Package"]);
        add.extend(0i32.to_le_bytes());
        fname(&mut add, idx[p.as_str()]);
        add.extend(0i32.to_le_bytes());
        // The blueprint class inside it.
        fname(&mut add, idx["/Script/Engine"]);
        fname(&mut add, idx["BlueprintGeneratedClass"]);
        add.extend((-(package_import as i32) - 1).to_le_bytes());
        fname(&mut add, idx[format!("{}_C", leaf(p)).as_str()]);
        add.extend(0i32.to_le_bytes());
        added += 1;
    }
    if added == 0 {
        return Ok(0);
    }
    let at = import_offset + import_count * 32;
    ensure!(at <= raw.len(), "import table beyond the file");
    let delta = add.len() as i64;
    let mut buf = raw[..at].to_vec();
    buf.extend(&add);
    buf.extend(&raw[at..]);
    let shifted = |v: i64| {
        if v > 0 && v >= at as i64 {
            v + delta
        } else {
            v
        }
    };
    let put_i32 = |buf: &mut Vec<u8>, p: usize, v: i64| {
        buf[p..p + 4].copy_from_slice(&(v as i32).to_le_bytes())
    };
    let put_i64 =
        |buf: &mut Vec<u8>, p: usize, v: i64| buf[p..p + 8].copy_from_slice(&v.to_le_bytes());
    for field in OFFSET_FIELDS {
        put_i32(
            &mut buf,
            pos[field],
            shifted(i32_at(&raw, pos[field])? as i64),
        );
    }
    put_i32(
        &mut buf,
        pos["ImportCount"],
        (import_count + 2 * added) as i64,
    );
    put_i32(
        &mut buf,
        pos["TotalHeaderSize"],
        i32_at(&raw, pos["TotalHeaderSize"])? as i64 + delta,
    );
    put_i64(
        &mut buf,
        pos["BulkDataStartOffset"],
        i64_at(&raw, pos["BulkDataStartOffset"])? + delta,
    );
    let export_offset = shifted(i32_at(&raw, pos["ExportOffset"])? as i64) as usize;
    for i in 0..i32_at(&raw, pos["ExportCount"])? as usize {
        let e = export_offset + i * 96 + 0x24; // SerialOffset
        let v = i64_at(&buf, e)?;
        put_i64(&mut buf, e, v + delta);
    }
    std::fs::write(uasset, buf)?;
    Ok(added)
}

/// Splits a name the way the engine stores it: "Foo_2" is "Foo" with number 3 (the number
/// is the suffix plus one; only the text and the suffix matter here). A suffix with a leading
/// zero ("_01") is part of the text. Returns (text, suffix digits).
fn split_name_number(s: &str) -> Option<(&str, &str)> {
    let t = s.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = &s[t.len()..];
    let base = t.strip_suffix('_')?;
    let ok =
        !digits.is_empty() && digits.len() < 10 && !(digits.len() > 1 && digits.starts_with('0'));
    ok.then_some((base, digits))
}

/// Cues placed straight on the game's class (RS_NATIVE_PARENT: "all", "0" to turn off, or cue
/// file names separated by commas). Jeff's ult aim cue and Jubilee's tree-wave cue by default.
fn native_parent_wanted(target: &str) -> bool {
    let leaf = target.rsplit('/').next().unwrap_or(target);
    match std::env::var("RS_NATIVE_PARENT") {
        Ok(v) => {
            let v = v.trim();
            match v.to_ascii_lowercase().as_str() {
                "" | "0" | "off" | "false" | "no" => false,
                "1" | "all" | "on" | "true" | "yes" => true,
                _ => v.split(',').any(|s| s.trim() == leaf),
            }
        }
        // Jeff's ult aim cue, and Jubilee's Christmas-tree wave (Snowy Sparkler, Vampy
        // Jammies): the skin cue's component overrides are lost behind a `_Base` copy.
        Err(_) => matches!(
            leaf,
            "Cue_Ability_Loop_10477101BP" | "Cue_Scope_Loop_10645103_BP"
        ),
    }
}

/// What `apply_native_parent` changes in a skin cue that subclasses the default blueprint cue.
struct NativePlan {
    native_pkg: String,
    pkg_num: i32,
    class_text: String,
    class_num: i32,
    parent: usize,       // import: the default blueprint class
    package: usize,      // import: the default's package
    cdo: usize,          // import: the default's default object
    orphans: Vec<usize>, // imports below the parent class
    donor: Option<usize>,
}

/// Import entries (32 bytes) as [ClassPackage, num, ClassName, num, Outer, ObjectName, num].
fn read_imports(raw: &[u8], pos: &HashMap<&str, usize>) -> Result<Vec<[i32; 7]>> {
    let off = i32_at(raw, pos["ImportOffset"])? as usize;
    let n = i32_at(raw, pos["ImportCount"])? as usize;
    (0..n)
        .map(|i| {
            let e = off + i * 32;
            let mut v = [0i32; 7];
            for (k, slot) in v.iter_mut().enumerate() {
                *slot = i32_at(raw, e + k * 4)?;
            }
            Ok(v)
        })
        .collect()
}

/// The import the class export's parent (SuperIndex) points at.
fn super_import(
    raw: &[u8],
    pos: &HashMap<&str, usize>,
    imports: &[[i32; 7]],
) -> Result<Option<usize>> {
    let e = i32_at(raw, pos["ExportOffset"])? as usize;
    let sup = i32_at(raw, e + 4)?;
    Ok((sup < 0 && ((-sup - 1) as usize) < imports.len()).then(|| (-sup - 1) as usize))
}

/// A skin cue that subclasses the default's blueprint cue only inherits the default's
/// component values: the game ignores what the subclass sets on the components the default
/// gets from the game's own class (its imports of them lose the link to the default's
/// components), so Jeff's ult aim disc (NS_104771_Flower_01 on SelectRegionFx) never appears
/// and the default's decal still draws. The fix is to give the skin's cue the game's class
/// the default derives from as its parent. This checks that is possible (the default's parent
/// is a script class and the skin's imports below its own parent are only things that class
/// has) and says what to change; Err(reason) means leave the cue as it is.
fn native_parent_plan(
    skin: &Path,
    default: &Path,
    target: &str,
) -> Result<std::result::Result<NativePlan, String>> {
    let draw = std::fs::read(default)?;
    let dpos = summary_positions(&draw)?;
    let dnames = name_entries(&draw, &dpos)?;
    let dimps = read_imports(&draw, &dpos)?;
    let dn = |i: i32| dnames.get(i as usize).map_or("", |n| n.0.as_str());
    let Some(s) = super_import(&draw, &dpos, &dimps)? else {
        return Ok(Err("the default has no parent class".into()));
    };
    let si = dimps[s];
    if dn(si[0]) != "/Script/CoreUObject" || dn(si[2]) != "Class" || si[4] >= 0 {
        return Ok(Err("the default's parent is not a script class".into()));
    }
    let dpkg = (-si[4] - 1) as usize;
    let pk = dimps[dpkg];
    if pk[4] != 0 || !dn(pk[5]).starts_with("/Script/") {
        return Ok(Err(
            "the default's parent class has no script package".into()
        ));
    }
    let native_pkg = dn(pk[5]).to_string();
    let pkg_num = pk[6];
    let class_text = dn(si[5]).to_string();
    let class_num = si[6];
    let cdo_name = format!("Default__{class_text}");
    let native_cdo = dimps
        .iter()
        .position(|im| im[4] == -(dpkg as i32) - 1 && dn(im[5]) == cdo_name && im[6] == class_num);
    let native_children: HashSet<String> = match native_cdo {
        Some(c) => dimps
            .iter()
            .filter(|im| im[4] == -(c as i32) - 1)
            .map(|im| dn(im[5]).to_string())
            .collect(),
        None => HashSet::new(),
    };

    let sraw = std::fs::read(skin)?;
    let spos = summary_positions(&sraw)?;
    let snames = name_entries(&sraw, &spos)?;
    let simps = read_imports(&sraw, &spos)?;
    let sn = |i: i32| snames.get(i as usize).map_or("", |n| n.0.as_str());
    if snames.iter().any(|n| n.0 == native_pkg) {
        return Ok(Err(format!("the skin's cue already names {native_pkg}")));
    }
    let Some(p) = super_import(&sraw, &spos, &simps)? else {
        return Ok(Err("the skin's cue has no parent class".into()));
    };
    let pi = simps[p];
    if sn(pi[0]) != "/Script/Engine" || sn(pi[2]) != "BlueprintGeneratedClass" || pi[4] >= 0 {
        return Ok(Err("the skin's parent is not a blueprint class".into()));
    }
    let q = (-pi[4] - 1) as usize;
    if simps[q][4] != 0 || sn(simps[q][5]) != target {
        return Ok(Err("the skin's parent is not the default cue".into()));
    }
    let class = sn(pi[5]).to_string();
    let cdo_name = format!("Default__{class}");
    let q_ref = -(q as i32) - 1;
    let Some(c) = simps
        .iter()
        .position(|im| im[4] == q_ref && sn(im[5]) == cdo_name)
    else {
        return Ok(Err(
            "the skin's cue does not import the default's default object".into(),
        ));
    };
    for (i, im) in simps.iter().enumerate() {
        if im[4] == q_ref && i != p && i != c {
            return Ok(Err(format!(
                "unexpected import {} in the default's package",
                sn(im[5])
            )));
        }
        if i != c && (sn(im[0]) == target || sn(im[2]) == class) {
            return Ok(Err(format!(
                "unexpected import {} of the default's class",
                sn(im[5])
            )));
        }
        if im[4] == -(c as i32) - 1 && !native_children.contains(sn(im[5])) {
            return Ok(Err(format!(
                "the class has no component {} the skin's cue takes its template from",
                sn(im[5])
            )));
        }
    }
    let orphans: Vec<usize> = simps
        .iter()
        .enumerate()
        .filter(|(_, im)| im[4] == -(p as i32) - 1)
        .map(|(i, _)| i)
        .collect();
    let donor = simps
        .iter()
        .position(|im| sn(im[5]) == "Default__SceneComponent");
    if !orphans.is_empty() && donor.is_none() {
        return Ok(Err(
            "no import to stand in for the parent's blueprint components".into(),
        ));
    }
    Ok(Ok(NativePlan {
        native_pkg,
        pkg_num,
        class_text,
        class_num,
        parent: p,
        package: q,
        cdo: c,
        orphans,
        donor,
    }))
}

/// Points the skin's parent class and default-object imports at the game's class (the
/// default's package import already carries its name: `place_cue` renamed it), and turns
/// the imports below the old blueprint class (they have no counterpart in the game's class)
/// into copies of a harmless import. The import table keeps its size.
fn apply_native_parent(dst: &Path, plan: &NativePlan) -> Result<String> {
    let class_i = ensure_name(dst, &plan.class_text)?;
    let cdo_i = ensure_name(dst, &format!("Default__{}", plan.class_text))?;
    let core_i = ensure_name(dst, "/Script/CoreUObject")?;
    let cls_i = ensure_name(dst, "Class")?;
    let mut raw = std::fs::read(dst)?;
    let pos = summary_positions(&raw)?;
    let off = i32_at(&raw, pos["ImportOffset"])? as usize;
    let e = |i: usize| off + i * 32;
    let pkg_name = i32_at(&raw, e(plan.package) + 20)?;
    fn put_at(raw: &mut [u8], at: usize, v: i32) {
        raw[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    // ClassPackage, ClassName, (Outer stays), ObjectName.
    put_at(&mut raw, e(plan.parent), core_i as i32);
    put_at(&mut raw, e(plan.parent) + 4, 0);
    put_at(&mut raw, e(plan.parent) + 8, cls_i as i32);
    put_at(&mut raw, e(plan.parent) + 12, 0);
    put_at(&mut raw, e(plan.parent) + 20, class_i as i32);
    put_at(&mut raw, e(plan.parent) + 24, plan.class_num);
    put_at(&mut raw, e(plan.package) + 24, plan.pkg_num);
    put_at(&mut raw, e(plan.cdo), pkg_name);
    put_at(&mut raw, e(plan.cdo) + 4, plan.pkg_num);
    put_at(&mut raw, e(plan.cdo) + 8, class_i as i32);
    put_at(&mut raw, e(plan.cdo) + 12, plan.class_num);
    put_at(&mut raw, e(plan.cdo) + 20, cdo_i as i32);
    put_at(&mut raw, e(plan.cdo) + 24, plan.class_num);
    if let Some(d) = plan.donor {
        let entry = raw[e(d)..e(d) + 32].to_vec();
        for &o in &plan.orphans {
            raw[e(o)..e(o) + 32].copy_from_slice(&entry);
        }
    }
    std::fs::write(dst, raw)?;
    Ok(format!(
        "parent is now {}.{} ({} import(s) below the old class replaced)",
        plan.native_pkg,
        plan.class_text,
        plan.orphans.len()
    ))
}

/// Appends a line to last_swap.log (the same file `swap` writes), for code without the closure.
fn note(m: &str) {
    use std::io::Write;
    let path = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("RivalsSwapper")
        .join("last_swap.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = writeln!(f, "{m}");
    }
}

/// Takes the area away from every `SelectRegionDecal` export of a cue: its DecalSize (three
/// doubles) becomes 0, and with `material` its DecalMaterial (a 4-byte package index found
/// through the import named like a decal material) becomes None. The data keeps its length.
/// Returns a short report for the log.
fn clear_decal(uasset: &Path, material: bool) -> Result<String> {
    let raw = std::fs::read(uasset)?;
    let pos = summary_positions(&raw)?;
    let names = name_entries(&raw, &pos)?;
    let decal_names: HashSet<usize> = names
        .iter()
        .enumerate()
        .filter(|(_, n)| n.0.starts_with("MI_") && n.0.contains("Decal"))
        .map(|(i, _)| i)
        .collect();
    let (import_offset, import_count) = (
        i32_at(&raw, pos["ImportOffset"])? as usize,
        i32_at(&raw, pos["ImportCount"])? as usize,
    );
    let mut refs: Vec<i32> = vec![];
    for i in 0..import_count {
        let e = import_offset + i * 32;
        if decal_names.contains(&(i32_at(&raw, e + 20)? as usize)) {
            refs.push(-(i as i32) - 1);
        }
    }
    let total = i32_at(&raw, pos["TotalHeaderSize"])? as i64;
    let exports = export_list(&raw, &pos)?;
    let mut uexp = std::fs::read(uasset.with_extension("uexp"))?;
    let mut seen = 0;
    let (mut sized, mut cleared) = (0, 0);
    let mut size_pat = vec![];
    for _ in 0..3 {
        size_pat.extend(2000f64.to_le_bytes());
    }
    for (name, size, offset) in &exports {
        if !name.starts_with("SelectRegionDecal#") {
            continue;
        }
        seen += 1;
        let at = usize::try_from(offset - total)?;
        let body = uexp
            .get_mut(at..at + *size as usize)
            .context("package truncated")?;
        if let Some(p) = body.windows(24).position(|w| w == size_pat.as_slice()) {
            body[p..p + 24].fill(0);
            sized += 1;
        }
        if material {
            for r in &refs {
                let pat = r.to_le_bytes();
                if let Some(p) = body.windows(4).position(|w| w == pat) {
                    body[p..p + 4].copy_from_slice(&0i32.to_le_bytes());
                    cleared += 1;
                    break;
                }
            }
        }
    }
    if sized + cleared > 0 {
        std::fs::write(uasset.with_extension("uexp"), uexp)?;
    }
    Ok(format!(
        "{seen} decal(s), size zeroed in {sized}, material cleared in {cleared} ({} material ref(s))",
        refs.len()
    ))
}

/// Mantis Chronal Harmony: the default's cue attaches its systems to the "root" bone through
/// its CueUserData_AttachCharacter; the skin's cue sets no socket. Where the skin's cue never
/// names "root", point the default's attachments at None (same length, so no table to fix).
/// Returns how many attachments changed.
fn clear_attach_socket(dst: &Path, skin: &Path) -> Result<usize> {
    let sraw = std::fs::read(skin)?;
    let spos = summary_positions(&sraw)?;
    if name_entries(&sraw, &spos)?.iter().any(|n| n.0 == "root") {
        return Ok(0);
    }
    let raw = std::fs::read(dst)?;
    let pos = summary_positions(&raw)?;
    let names = name_entries(&raw, &pos)?;
    let (Some(root), Some(none)) = (
        names.iter().position(|n| n.0 == "root"),
        names.iter().position(|n| n.0 == "None"),
    ) else {
        return Ok(0);
    };
    let total = i32_at(&raw, pos["TotalHeaderSize"])? as i64;
    let exports = export_list(&raw, &pos)?;
    let mut uexp = std::fs::read(dst.with_extension("uexp"))?;
    let (root, none) = (root as u32, none as u32);
    let mut pattern = root.to_le_bytes().to_vec();
    pattern.extend([0u8; 4]);
    let mut changed = 0;
    for (name, size, offset) in &exports {
        if !name.starts_with("CueUserData_AttachCharacter") {
            continue;
        }
        let at = usize::try_from(offset - total)?;
        let body = uexp
            .get_mut(at..at + *size as usize)
            .context("package truncated")?;
        let Some(p) = body.windows(8).position(|w| w == pattern.as_slice()) else {
            continue;
        };
        body[p..p + 4].copy_from_slice(&none.to_le_bytes());
        changed += 1;
    }
    if changed > 0 {
        std::fs::write(dst.with_extension("uexp"), uexp)?;
    }
    Ok(changed)
}

/// Where the skin's cue has a CueUserData_AttachCharacter, makes the same object in `dst`
/// (the default's cue) name the same socket. Same size (a name index), so no table to fix.
/// Returns how many attachments changed.
fn copy_attach_socket(dst: &Path, skin: &Path) -> Result<usize> {
    let sraw = std::fs::read(skin)?;
    let spos = summary_positions(&sraw)?;
    let snames = name_entries(&sraw, &spos)?;
    let suexp = std::fs::read(skin.with_extension("uexp"))?;
    let stotal = i32_at(&sraw, spos["TotalHeaderSize"])? as i64;
    let mut socket: Option<String> = None;
    for (name, size, offset) in export_list(&sraw, &spos)? {
        if !name.starts_with("CueUserData_AttachCharacter") {
            continue;
        }
        let at = usize::try_from(offset - stotal)?;
        let Some(body) = suexp.get(at..at + size as usize) else {
            continue;
        };
        if body.len() < 10 {
            continue;
        }
        let idx = u32::from_le_bytes(body[2..6].try_into()?) as usize;
        let num = u32::from_le_bytes(body[6..10].try_into()?);
        if num == 0 {
            if let Some(n) = snames.get(idx) {
                socket = Some(n.0.clone());
                break;
            }
        }
    }
    // Envious Emerald's Buff cue attaches through CueData_AttachCharacter_WithOffset (its plain
    // CueUserData_AttachCharacter_0 is an empty stub) and names only the root bone.
    if socket.is_none()
        && export_list(&sraw, &spos)?
            .iter()
            .any(|(n, ..)| n.starts_with("CueData_AttachCharacter_WithOffset"))
        && snames.iter().any(|n| n.0 == "root")
    {
        socket = Some("root".to_string());
    }
    // RS_BUFF_SOCKET=<bone name> forces the socket by hand (to place the effect: root, pelvis,
    // spine_01 ...); a name the skeleton lacks leaves the effect unattached.
    if let Ok(v) = std::env::var("RS_BUFF_SOCKET") {
        if !v.trim().is_empty() {
            socket = Some(v.trim().to_string());
        }
    }
    let Some(socket) = socket else {
        return Ok(0);
    };
    let want = ensure_name(dst, &socket)? as u32;
    let raw = std::fs::read(dst)?;
    let pos = summary_positions(&raw)?;
    let names = name_entries(&raw, &pos)?;
    let total = i32_at(&raw, pos["TotalHeaderSize"])? as i64;
    let mut uexp = std::fs::read(dst.with_extension("uexp"))?;
    let mut changed = 0;
    for (name, size, offset) in export_list(&raw, &pos)? {
        if !name.starts_with("CueUserData_AttachCharacter") {
            continue;
        }
        let at = usize::try_from(offset - total)?;
        let Some(body) = uexp.get_mut(at..at + size as usize) else {
            continue;
        };
        if body.len() < 10 {
            continue;
        }
        let idx = u32::from_le_bytes(body[2..6].try_into()?);
        let num = u32::from_le_bytes(body[6..10].try_into()?);
        if num == 0 && idx != want && (idx as usize) < names.len() {
            body[2..6].copy_from_slice(&want.to_le_bytes());
            changed += 1;
        }
    }
    if changed > 0 {
        std::fs::write(dst.with_extension("uexp"), uexp)?;
    }
    Ok(changed)
}

/// Retargets the soft mesh pointer of a skin's hologram cue (`LokiMirrirMesh`) from the skin's
/// own mesh (.../<skin>/Meshes/SK_<hero>_<skin>) to the default skin's
/// (.../<target>/Meshes/SK_<hero>_<target>). A trailing `_<digits>` is stored by the engine as
/// a number on the name (text `SK_<hero>` + number id+1), so the references' numbers are patched
/// as well as the name entry; if the names are stored whole they are simply renamed.
fn retarget_mirror_mesh(
    dst: &Path,
    target: &str,
    hero: &str,
    skin: &str,
    target_id: &str,
) -> Result<String> {
    let raw = std::fs::read(dst)?;
    let pos = summary_positions(&raw)?;
    let entries = name_entries(&raw, &pos)?;
    let pkg_old = format!("/Game/Marvel/Characters/{hero}/{skin}/Meshes/SK_{hero}");
    let pkg_new = format!("/Game/Marvel/Characters/{hero}/{target_id}/Meshes/SK_{hero}");
    let leaf = format!("SK_{hero}");
    let ip = entries.iter().position(|e| e.0 == pkg_old);
    let il = entries.iter().position(|e| e.0 == leaf);
    let mut renames: HashMap<String, String> = HashMap::new();
    let note;
    if let (Some(ip), Some(il)) = (ip, il) {
        let old_num = skin.parse::<u32>()? + 1;
        let new_num = target_id.parse::<u32>()? + 1;
        let uexp_path = dst.with_extension("uexp");
        let mut uexp = std::fs::read(&uexp_path)?;
        let mut hits = 0;
        for o in 0..uexp.len().saturating_sub(7) {
            let idx = u32::from_le_bytes(uexp[o..o + 4].try_into()?);
            let num = u32::from_le_bytes(uexp[o + 4..o + 8].try_into()?);
            if (idx as usize == ip || idx as usize == il) && num == old_num {
                uexp[o + 4..o + 8].copy_from_slice(&new_num.to_le_bytes());
                hits += 1;
            }
        }
        ensure!(hits > 0, "no reference to the skin's mesh found");
        std::fs::write(&uexp_path, uexp)?;
        renames.insert(pkg_old, pkg_new);
        note = format!("number {old_num} -> {new_num} in {hits} name reference(s)");
    } else {
        let full_old = format!("{pkg_old}_{skin}");
        ensure!(
            entries.iter().any(|e| e.0 == full_old),
            "mesh names not found"
        );
        renames.insert(full_old, format!("{pkg_new}_{target_id}"));
        renames.insert(
            format!("SK_{hero}_{skin}"),
            format!("SK_{hero}_{target_id}"),
        );
        note = "names renamed".to_string();
    }
    relocate_package(dst, target, &renames)?;
    Ok(note)
}

/// Finds an array of soft object paths (`int32 count`, then per element two FNames and an empty
/// FString: 20 bytes) in an export body whose names are asset paths; the longest one wins.
fn find_soft_array(body: &[u8], names: &[(String, usize, usize)]) -> Option<(usize, usize)> {
    let u32_at = |o: usize| u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
    let mut best: Option<(usize, usize)> = None;
    for o in 0..body.len().saturating_sub(24) {
        let n = u32_at(o) as usize;
        if !(1..=64).contains(&n) || o + 4 + 20 * n > body.len() {
            continue;
        }
        let ok = (0..n).all(|k| {
            let r = o + 4 + 20 * k;
            let (p, a) = (u32_at(r) as usize, u32_at(r + 8) as usize);
            u32_at(r + 16) == 0
                && names.get(p).is_some_and(|x| x.0.starts_with("/Game/"))
                && names
                    .get(a)
                    .is_some_and(|x| !x.0.is_empty() && !x.0.starts_with('/'))
        });
        if ok && best.is_none_or(|(_, bn)| n > bn) {
            best = Some((o, n));
        }
    }
    best
}

/// Like `find_soft_array`, but for a blueprint's override list, which keeps empty entries
/// (both names `None`) for the slots it leaves alone. At least half the entries must be real.
fn find_soft_array_loose(body: &[u8], names: &[(String, usize, usize)]) -> Option<(usize, usize)> {
    let u32_at = |o: usize| u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
    let none = |i: usize| {
        names
            .get(i)
            .is_some_and(|x| x.0 == "None" || x.0.is_empty())
    };
    let real = |p: usize, a: usize| {
        names.get(p).is_some_and(|x| x.0.starts_with("/Game/"))
            && names
                .get(a)
                .is_some_and(|x| !x.0.is_empty() && !x.0.starts_with('/') && x.0 != "None")
    };
    let mut best: Option<(usize, usize)> = None;
    for o in 0..body.len().saturating_sub(24) {
        let n = u32_at(o) as usize;
        if !(4..=64).contains(&n) || o + 4 + 20 * n > body.len() {
            continue;
        }
        let mut good = 0;
        let ok = (0..n).all(|k| {
            let r = o + 4 + 20 * k;
            let (p, a) = (u32_at(r) as usize, u32_at(r + 8) as usize);
            if u32_at(r + 16) != 0 {
                return false;
            }
            if real(p, a) {
                good += 1;
                true
            } else {
                none(p) && none(a)
            }
        });
        if ok && good >= 3 && good * 2 >= n && best.is_none_or(|(_, bn)| n > bn) {
            best = Some((o, n));
        }
    }
    best
}

/// A recolor's hologram, once `dst` holds the base skin's list of materials: the recolor's
/// blueprint (`child`, its `<id>_ChildBP`) dresses the base mesh slot by slot, so slot `i` of the
/// list takes the `Materials/Mirror` twin of the blueprint's material `i` when the recolor
/// ships one (the slots it leaves empty or has no twin for keep the base's). Returns the
/// slots it changed with the new material's name.
fn recolor_mirror_slots(
    dst: &Path,
    child: &Path,
    hero: &str,
    rec_id: &str,
    rec_set: &HashSet<String>,
) -> Result<Vec<(usize, String)>> {
    let craw = std::fs::read(child)?;
    let cpos = summary_positions(&craw)?;
    let cnames = name_entries(&craw, &cpos)?;
    let cuexp = std::fs::read(child.with_extension("uexp"))?;
    let ctotal = i32_at(&craw, cpos["TotalHeaderSize"])? as i64;
    let (_, csize, coffset) = export_list(&craw, &cpos)?
        .into_iter()
        .find(|e| e.0 == "Mesh")
        .context("the recolor's blueprint has no Mesh component")?;
    let cat = usize::try_from(coffset - ctotal)?;
    let cbody = cuexp
        .get(cat..cat + csize as usize)
        .context("package truncated")?;
    let (cstart, ccount) = find_soft_array_loose(cbody, &cnames)
        .context("no material list in the recolor's blueprint")?;
    let mut wanted: Vec<Option<(String, String)>> = vec![];
    for k in 0..ccount {
        let r = cstart + 4 + 20 * k;
        let rd = |o: usize| u32::from_le_bytes(cbody[o..o + 4].try_into().unwrap()) as usize;
        let leaf = cnames[rd(r + 8)].0.clone();
        let pkg = format!("/Game/Marvel/Characters/{hero}/{rec_id}/Materials/Mirror/{leaf}");
        let is_body = cnames[rd(r)].0.starts_with("/Game/")
            && leaf.starts_with("MI_")
            && !leaf.starts_with("MI_WP");
        wanted.push(if is_body && rec_set.contains(&pkg.to_ascii_lowercase()) {
            Some((pkg, leaf))
        } else {
            None
        });
    }
    for (pkg, leaf) in wanted.iter().flatten() {
        ensure_name(dst, pkg)?;
        ensure_name(dst, leaf)?;
    }

    let raw = std::fs::read(dst)?;
    let pos = summary_positions(&raw)?;
    let names = name_entries(&raw, &pos)?;
    let mut uexp = std::fs::read(dst.with_extension("uexp"))?;
    let total = i32_at(&raw, pos["TotalHeaderSize"])? as i64;
    let (_, size, offset) = export_list(&raw, &pos)?
        .into_iter()
        .find(|e| e.0.starts_with("LokiMirrirMesh"))
        .context("the default's cue has no LokiMirrirMesh")?;
    let at = usize::try_from(offset - total)?;
    let body = uexp
        .get(at..at + size as usize)
        .context("package truncated")?;
    let (start, count) =
        find_soft_array(body, &names).context("no material list in the default's cue")?;
    let find = |s: &str| names.iter().position(|n| n.0 == s).context("name missing");
    let mut changed = vec![];
    for (i, w) in wanted.iter().enumerate().take(count) {
        let Some((pkg, leaf)) = w else { continue };
        let r = at + start + 4 + 20 * i;
        let cur = u32::from_le_bytes(uexp[r + 8..r + 12].try_into().unwrap()) as usize;
        if names.get(cur).is_some_and(|n| &n.0 == leaf) {
            continue;
        }
        uexp[r..r + 4].copy_from_slice(&(find(pkg)? as u32).to_le_bytes());
        uexp[r + 4..r + 8].copy_from_slice(&0u32.to_le_bytes());
        uexp[r + 8..r + 12].copy_from_slice(&(find(leaf)? as u32).to_le_bytes());
        uexp[r + 12..r + 16].copy_from_slice(&0u32.to_le_bytes());
        changed.push((i, leaf.clone()));
    }
    std::fs::write(dst.with_extension("uexp"), uexp)?;
    Ok(changed)
}

/// Gives the hologram component (`LokiMirrirMesh`) of the default's cue the skin cue's list of
/// materials, element for element: the list is indexed by the slots of the skin's mesh, which is
/// the mesh the swap puts on the default's path. The list may be longer or shorter than the
/// default's. Returns the length of the list.
fn copy_mirror_materials(dst: &Path, skin: &Path) -> Result<usize> {
    let sraw = std::fs::read(skin)?;
    let spos = summary_positions(&sraw)?;
    let snames = name_entries(&sraw, &spos)?;
    let suexp = std::fs::read(skin.with_extension("uexp"))?;
    let stotal = i32_at(&sraw, spos["TotalHeaderSize"])? as i64;
    let (_, ssize, soffset) = export_list(&sraw, &spos)?
        .into_iter()
        .find(|e| e.0.starts_with("LokiMirrirMesh"))
        .context("the skin's cue has no LokiMirrirMesh")?;
    let sat = usize::try_from(soffset - stotal)?;
    let sbody = suexp
        .get(sat..sat + ssize as usize)
        .context("package truncated")?;
    let (sstart, scount) =
        find_soft_array(sbody, &snames).context("no material list in the skin's cue")?;
    let mut list: Vec<(String, u32, String, u32)> = vec![];
    for k in 0..scount {
        let r = sstart + 4 + 20 * k;
        let rd = |o: usize| u32::from_le_bytes(sbody[o..o + 4].try_into().unwrap());
        list.push((
            snames[rd(r) as usize].0.clone(),
            rd(r + 4),
            snames[rd(r + 8) as usize].0.clone(),
            rd(r + 12),
        ));
    }
    for (p, _, a, _) in &list {
        ensure_name(dst, p)?;
        ensure_name(dst, a)?;
    }

    let mut raw = std::fs::read(dst)?;
    let pos = summary_positions(&raw)?;
    let names = name_entries(&raw, &pos)?;
    let mut uexp = std::fs::read(dst.with_extension("uexp"))?;
    let total = i32_at(&raw, pos["TotalHeaderSize"])? as i64;
    let exports = export_list(&raw, &pos)?;
    let index = exports
        .iter()
        .position(|e| e.0.starts_with("LokiMirrirMesh"))
        .context("the default's cue has no LokiMirrirMesh")?;
    let (_, size, offset) = &exports[index];
    let at = usize::try_from(offset - total)?;
    let body = uexp
        .get(at..at + *size as usize)
        .context("package truncated")?;
    let (start, count) =
        find_soft_array(body, &names).context("no material list in the default's cue")?;
    let find = |s: &str| names.iter().position(|n| n.0 == s).context("name missing");
    let mut bytes = (list.len() as u32).to_le_bytes().to_vec();
    for (p, np, a, na) in &list {
        bytes.extend((find(p)? as u32).to_le_bytes());
        bytes.extend(np.to_le_bytes());
        bytes.extend((find(a)? as u32).to_le_bytes());
        bytes.extend(na.to_le_bytes());
        bytes.extend([0u8; 4]);
    }
    let old_len = 4 + 20 * count;
    let delta = bytes.len() as i64 - old_len as i64;
    uexp.splice(at + start..at + start + old_len, bytes);
    let first = i32_at(&raw, pos["ExportOffset"])? as usize;
    for (i, (_, size, off)) in exports.iter().enumerate() {
        let e = first + i * 96;
        let new_size = if i == index { size + delta } else { *size };
        let new_off = if *off > *offset { off + delta } else { *off };
        raw[e + 0x1c..e + 0x24].copy_from_slice(&new_size.to_le_bytes());
        raw[e + 0x24..e + 0x2c].copy_from_slice(&new_off.to_le_bytes());
    }
    let b = pos["BulkDataStartOffset"];
    let bulk = i64_at(&raw, b)? + delta;
    raw[b..b + 8].copy_from_slice(&bulk.to_le_bytes());
    std::fs::write(dst, raw)?;
    std::fs::write(dst.with_extension("uexp"), uexp)?;
    Ok(list.len())
}

/// Gives the component templates of `dst` (the default's cue, already carrying the skin's
/// systems) the one extra property the same-named template of the skin's cue sets, when the
/// skin's cue names bAbsoluteRotation. The blueprint also keeps a list of the properties
/// that differ from the class defaults (cooked component instancing data, in the SCS node):
/// the game only applies the listed ones, so the property goes there too. Returns how many
/// templates changed.
fn copy_absolute_rotation(dst: &Path, skin: &Path) -> Result<usize> {
    const FLAG: &str = "bAbsoluteRotation";
    let (sraw, spos) = {
        let raw = std::fs::read(skin)?;
        let pos = summary_positions(&raw)?;
        (raw, pos)
    };
    if !name_entries(&sraw, &spos)?.iter().any(|n| n.0 == FLAG) {
        return Ok(0);
    }
    let suexp = std::fs::read(skin.with_extension("uexp"))?;
    let skin_total = i32_at(&sraw, spos["TotalHeaderSize"])? as i64;
    let skin_exports = export_list(&sraw, &spos)?;

    let flag_name = ensure_name(dst, FLAG)?;
    let mut raw = std::fs::read(dst)?;
    let pos = summary_positions(&raw)?;
    let mut uexp = std::fs::read(dst.with_extension("uexp"))?;
    let total = i32_at(&raw, pos["TotalHeaderSize"])? as i64;
    let exports = export_list(&raw, &pos)?;
    let names = name_entries(&raw, &pos)?;

    // Edits to the .uexp: (export index, position, bytes removed, bytes inserted).
    let mut ops: Vec<(usize, usize, usize, Vec<u8>)> = vec![];
    let mut templates = 0;
    for (i, (name, size, offset)) in exports.iter().enumerate() {
        if !name.contains("_GEN_VARIABLE#") || name.starts_with("DefaultSceneRoot") {
            continue;
        }
        let Some((_, ssize, soffset)) = skin_exports.iter().find(|e| &e.0 == name) else {
            continue;
        };
        let at = usize::try_from(offset - total)?;
        let sat = usize::try_from(soffset - skin_total)?;
        let (Ok((have, len)), Ok((skin_has, _))) =
            (header_indices(&uexp, at), header_indices(&suexp, sat))
        else {
            continue;
        };
        let extra: Vec<u32> = skin_has
            .iter()
            .copied()
            .filter(|v| !have.contains(v))
            .collect();
        if extra.len() != 1 || have.iter().any(|v| !skin_has.contains(v)) {
            continue;
        }
        let mut all = have.clone();
        all.extend(extra);
        all.sort_unstable();
        ensure!(
            header_bytes(&have) == uexp[at..at + len],
            "unexpected property header encoding"
        );
        // The skin's template is the default's with one byte (1) added in front of the
        // tail both end with.
        let ours = uexp
            .get(at..at + *size as usize)
            .context("package truncated")?;
        let theirs = suexp
            .get(sat..sat + *ssize as usize)
            .context("package truncated")?;
        let tail = ours
            .iter()
            .rev()
            .zip(theirs.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        if tail + 1 >= theirs.len() || theirs[theirs.len() - tail - 1] != 1 || tail == 0 {
            continue;
        }
        ops.push((i, at + ours.len() - tail, 0, vec![1]));
        ops.push((i, at, len, header_bytes(&all)));
        templates += 1;
    }
    if templates == 0 {
        return Ok(0);
    }

    // The list of changed properties: entries are `80 07 02 <name> <number> <class>`, kept
    // in property order, and the one for AssetUserData comes right after where the new
    // one goes. The list starts with its length (an int32) in front of the first entry.
    let aud = names
        .iter()
        .position(|n| n.0 == "AssetUserData")
        .context("no AssetUserData name")?;
    let mut hit = None;
    let mut hits = 0;
    for (i, (name, size, offset)) in exports.iter().enumerate() {
        if !name.starts_with("SCS_Node") {
            continue;
        }
        let at = usize::try_from(offset - total)?;
        let b = uexp
            .get(at..at + *size as usize)
            .context("package truncated")?;
        let mut pattern = vec![0x80, 0x07, 0x02];
        pattern.extend((aud as u32).to_le_bytes());
        pattern.extend([0u8; 4]);
        let Some(p) = b
            .windows(pattern.len())
            .position(|w| w == pattern.as_slice())
        else {
            continue;
        };
        let Some(q) = b.windows(3).position(|w| w == [0x80, 0x07, 0x02]) else {
            continue;
        };
        if q < 4 || p + 15 > b.len() {
            continue;
        }
        let count = i32::from_le_bytes(b[q - 4..q].try_into()?);
        if !(1..=64).contains(&count) {
            continue;
        }
        let mut entry = vec![0x80, 0x07, 0x02];
        entry.extend((flag_name as u32).to_le_bytes());
        entry.extend([0u8; 4]);
        entry.extend(&b[p + 11..p + 15]); // owner class, as in the AssetUserData entry
        hits += 1;
        hit = Some((i, at + q - 4, count, at + p, entry));
    }
    if let (1, Some((i, count_at, count, entry_at, entry))) = (hits, hit) {
        ops.push((i, entry_at, 0, entry));
        ops.push((i, count_at, 4, (count + 1).to_le_bytes().to_vec()));
    }

    // Splice from the back so earlier positions stay valid, then fix the export table.
    let mut grown = vec![0i64; exports.len()];
    ops.sort_by_key(|o| std::cmp::Reverse(o.1));
    for (i, at, remove, insert) in &ops {
        grown[*i] += insert.len() as i64 - *remove as i64;
        uexp.splice(*at..*at + *remove, insert.iter().copied());
    }
    let first = i32_at(&raw, pos["ExportOffset"])? as usize;
    for (i, (_, size, offset)) in exports.iter().enumerate() {
        let before: i64 = exports
            .iter()
            .enumerate()
            .filter(|(j, e)| *j != i && e.2 < *offset)
            .map(|(j, _)| grown[j])
            .sum();
        let e = first + i * 96;
        raw[e + 0x1c..e + 0x24].copy_from_slice(&(size + grown[i]).to_le_bytes());
        raw[e + 0x24..e + 0x2c].copy_from_slice(&(offset + before).to_le_bytes());
    }
    let b = pos["BulkDataStartOffset"];
    let bulk = i64_at(&raw, b)? + grown.iter().sum::<i64>();
    raw[b..b + 8].copy_from_slice(&bulk.to_le_bytes());
    std::fs::write(dst, raw)?;
    std::fs::write(dst.with_extension("uexp"), uexp)?;
    Ok(templates)
}

/// Offsets and values of the ints in an export's data within 10 of `base`.
fn ids_near(body: &[u8], base: i32) -> Vec<(usize, i32)> {
    (0..body.len().saturating_sub(3))
        .filter_map(|i| {
            let v = i32::from_le_bytes(body[i..i + 4].try_into().ok()?);
            (v.abs_diff(base) <= 10).then_some((i, v))
        })
        .collect()
}

/// A skin's Buff cue sets its own LoopAudioID (the transformed hero's music loop: Loki's
/// Seaside Siren 10166103, Envious Emerald 10166104, the default 10166102 = the cue's number
/// `base`) in its class defaults, where the swap keeps the default's. Copies the skin's id
/// over the default's first one (LoopAudioID comes before BuffID, which equals the default's
/// own and must stay). Returns the skin's id when it patched something.
fn copy_loop_audio(dst: &Path, skin: &Path, base: i32) -> Result<Option<i32>> {
    let class_defaults = |file: &Path| -> Result<(Vec<u8>, usize, usize)> {
        let raw = std::fs::read(file)?;
        let pos = summary_positions(&raw)?;
        let total = i32_at(&raw, pos["TotalHeaderSize"])? as i64;
        let (_, size, offset) = export_list(&raw, &pos)?
            .into_iter()
            .find(|e| e.0.starts_with("Default__"))
            .context("no class defaults")?;
        let uexp = std::fs::read(file.with_extension("uexp"))?;
        let at = usize::try_from(offset - total)?;
        ensure!(at + size as usize <= uexp.len(), "package truncated");
        Ok((uexp, at, size as usize))
    };
    let (suexp, sat, ssize) = class_defaults(skin)?;
    let theirs: Vec<i32> = ids_near(&suexp[sat..sat + ssize], base)
        .into_iter()
        .map(|(_, v)| v)
        .filter(|v| *v != base)
        .collect();
    let [want] = theirs[..] else {
        return Ok(None);
    };
    let (mut uexp, at, size) = class_defaults(dst)?;
    let Some((i, _)) = ids_near(&uexp[at..at + size], base)
        .into_iter()
        .find(|(_, v)| *v == base)
    else {
        return Ok(None);
    };
    uexp[at + i..at + i + 4].copy_from_slice(&want.to_le_bytes());
    std::fs::write(dst.with_extension("uexp"), uexp)?;
    Ok(Some(want))
}

/// (uexp bytes, start, size) of a cue package's class defaults export.
fn cue_defaults(file: &Path) -> Result<(Vec<u8>, usize, usize)> {
    let raw = std::fs::read(file)?;
    let pos = summary_positions(&raw)?;
    let total = i32_at(&raw, pos["TotalHeaderSize"])? as i64;
    let (_, size, offset) = export_list(&raw, &pos)?
        .into_iter()
        .find(|e| e.0.starts_with("Default__"))
        .context("no class defaults")?;
    let uexp = std::fs::read(file.with_extension("uexp"))?;
    let at = usize::try_from(offset - total)?;
    ensure!(at + size as usize <= uexp.len(), "package truncated");
    Ok((uexp, at, size as usize))
}

/// A skin cue whose class defaults start with one audio id near the cue's own number `base`
/// (LoopAudioID is the first property of a cue; the skin's cue sets just that one): returns
/// the id and the schema index of that first property.
fn skin_cue_audio(skin: &Path, base: i32) -> Result<Option<(i32, u32)>> {
    let (u, at, size) = cue_defaults(skin)?;
    let (idx, hlen) = header_indices(&u, at)?;
    let others: Vec<(usize, i32)> = ids_near(&u[at..at + size], base)
        .into_iter()
        .filter(|(_, v)| *v != base)
        .collect();
    let [(i, want)] = others[..] else {
        return Ok(None);
    };
    if i != hlen {
        return Ok(None);
    }
    Ok(idx.first().map(|f| (want, *f)))
}

/// Puts `want` over the default cue's first property when that is the same schema property
/// as the skin's and holds an id near `base`. Returns whether it changed anything.
fn apply_cue_audio(dst: &Path, base: i32, want: i32, first: u32) -> Result<bool> {
    let (mut u, at, size) = cue_defaults(dst)?;
    let (idx, hlen) = header_indices(&u, at)?;
    if idx.first() != Some(&first) {
        return Ok(false);
    }
    let Some((i, have)) = ids_near(&u[at..at + size], base).into_iter().next() else {
        return Ok(false);
    };
    if i != hlen || have == want {
        return Ok(false);
    }
    u[at + i..at + i + 4].copy_from_slice(&want.to_le_bytes());
    std::fs::write(dst.with_extension("uexp"), u)?;
    Ok(true)
}

/// Gives the default Loki Buff cue's Niagara component a RelativeLocation (0, 0, z): Envious
/// Emerald's real cue attaches with a +30 Z offset (CueData_AttachCharacter_WithOffset), which
/// puts its glass shards around the head instead of at the root. The component's properties
/// are 0, 3 (parameters), 189 (AttachParent), 194 (RelativeRotation), 228 (AssetUserData);
/// RelativeLocation is 193, a vector of three doubles in front of the rotation, which is
/// always followed by the 8-byte AssetUserData entry and the 8 bytes closing the export.
fn raise_buff_component(dst: &Path, z: f64) -> Result<usize> {
    let mut raw = std::fs::read(dst)?;
    let pos = summary_positions(&raw)?;
    let mut uexp = std::fs::read(dst.with_extension("uexp"))?;
    let total = i32_at(&raw, pos["TotalHeaderSize"])? as i64;
    let exports = export_list(&raw, &pos)?;

    let mut ops: Vec<(usize, usize, usize, Vec<u8>)> = vec![];
    for (i, (name, size, offset)) in exports.iter().enumerate() {
        if !name.starts_with("InStableNiagara") {
            continue;
        }
        let at = usize::try_from(offset - total)?;
        let Ok((have, len)) = header_indices(&uexp, at) else {
            continue;
        };
        if have != [0, 3, 189, 194, 228] || header_bytes(&have) != uexp[at..at + len] {
            continue;
        }
        let end = at + *size as usize;
        ensure!(end <= uexp.len(), "package truncated");
        // Rotation (24) + AssetUserData (8) + closing 8 bytes.
        let rot = end.checked_sub(40).context("export too small")?;
        let mut all = have.clone();
        all.push(193);
        all.sort_unstable();
        let mut vector = vec![];
        for v in [0.0f64, 0.0, z] {
            vector.extend(v.to_le_bytes());
        }
        ops.push((i, rot, 0, vector));
        ops.push((i, at, len, header_bytes(&all)));
    }
    if ops.is_empty() {
        return Ok(0);
    }
    let count = ops.len() / 2;

    let mut grown = vec![0i64; exports.len()];
    ops.sort_by_key(|o| std::cmp::Reverse(o.1));
    for (i, at, remove, insert) in &ops {
        grown[*i] += insert.len() as i64 - *remove as i64;
        uexp.splice(*at..*at + *remove, insert.iter().copied());
    }
    let first = i32_at(&raw, pos["ExportOffset"])? as usize;
    for (i, (_, size, offset)) in exports.iter().enumerate() {
        let before: i64 = exports
            .iter()
            .enumerate()
            .filter(|(j, e)| *j != i && e.2 < *offset)
            .map(|(j, _)| grown[j])
            .sum();
        let e = first + i * 96;
        raw[e + 0x1c..e + 0x24].copy_from_slice(&(size + grown[i]).to_le_bytes());
        raw[e + 0x24..e + 0x2c].copy_from_slice(&(offset + before).to_le_bytes());
    }
    let b = pos["BulkDataStartOffset"];
    let bulk = i64_at(&raw, b)? + grown.iter().sum::<i64>();
    raw[b..b + 8].copy_from_slice(&bulk.to_le_bytes());
    std::fs::write(dst, raw)?;
    std::fs::write(dst.with_extension("uexp"), uexp)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moves a real mesh onto another skin's path and name: the FolderName and
    /// the top-level object name must both follow. Run: cargo test relocate -- --ignored
    #[test]
    #[ignore]
    fn relocate_roundtrip() {
        let paks = PathBuf::from(crate::settings::Settings::load().game_paks_dir);
        let game = Game::open(&paks).unwrap();
        let tmp = std::env::temp_dir().join("rivals_swapper_relocate");
        let _ = std::fs::remove_dir_all(&tmp);
        let mesh = game
            .extract_package(
                "/Game/Marvel/Characters/1048/1048301/Meshes/SK_1048_1048301",
                &tmp.join("x"),
            )
            .unwrap();
        let target = "/Game/Marvel/Characters/1048/1048001/Meshes/SK_1048_1048001";
        let old = relocate_package(&mesh, target, &HashMap::new()).unwrap();
        assert_eq!(
            old,
            "/Game/Marvel/Characters/1048/1048301/Meshes/SK_1048_1048301"
        );
        assert_eq!(
            package_identity(&mesh).unwrap(),
            (target.to_string(), "SK_1048_1048001".to_string())
        );
    }

    #[test]
    fn material_slots_match() {
        let base = "/Game/Marvel/Characters/1046/1046001/Materials";
        let retex = "/Game/Marvel/Characters/1046/1046101/Materials";
        let cape = "/Game/Marvel/Characters/1046/1046300/Materials/MI_1046300_Cape_01";
        let mesh_names: Vec<String> = vec![
            format!("{base}/MI_1046001_Boby"),
            "MI_1046001_Boby".into(),
            format!("{base}/MI_1046001_Hair_01"),
            "MI_1046001_Hair_01".into(),
            format!("{base}/MI_1046001_Eyes_01"),
            format!("{base}/MI_1046001_Eyes_02"),
            format!("{base}/MI_1046001_Tooth"),
            format!("{base}/MI_Hero_1046001_Equip_01"),
            format!("{base}/Lobby/MI_1046001_Head"),
            cape.to_string(),
        ];
        let materials: HashMap<String, String> = [
            "Body", "Hair_01", "Eyes", "Cape", "Tooth_01", "Tooth_02", "Equip01",
        ]
        .map(|s| (s.to_string(), format!("{retex}/MI_1046101_{s}")))
        .into();
        let r = material_renames(&mesh_names, &materials, false);
        assert_eq!(
            r[&format!("{base}/MI_1046001_Boby")],
            format!("{retex}/MI_1046101_Body")
        ); // typo
        assert_eq!(r["MI_1046001_Boby"], "MI_1046101_Body"); // object name follows
        assert_eq!(
            r[&format!("{base}/MI_1046001_Hair_01")],
            format!("{retex}/MI_1046101_Hair_01")
        ); // exact
        assert_eq!(r[cape], format!("{retex}/MI_1046101_Cape")); // other skin's MI, number stripped
        // Both eye slots take the one Eyes material; Tooth has two candidates, so it's left alone.
        assert_eq!(
            r[&format!("{base}/MI_1046001_Eyes_02")],
            format!("{retex}/MI_1046101_Eyes")
        );
        assert!(!r.contains_key(&format!("{base}/MI_1046001_Tooth")));
        assert!(!r.keys().any(|k| k.contains("/Lobby/")));
        // Hero-name infix on the mesh side, no underscore on the retexture side.
        assert_eq!(
            r[&format!("{base}/MI_Hero_1046001_Equip_01")],
            format!("{retex}/MI_1046101_Equip01")
        );
        assert!(
            one_edit_apart("boby", "body")
                && one_edit_apart("eye", "eyes")
                && !one_edit_apart("hair", "hand")
        );
    }

    #[test]
    fn fname_split() {
        assert_eq!(split_fname("SK_1048_1048301"), ("SK_1048", 1048302));
        assert_eq!(split_fname("MI_1048001_Body_01"), ("MI_1048001_Body_01", 0)); // leading zero isn't split
        assert_eq!(split_fname("GAL_SkinConfig"), ("GAL_SkinConfig", 0));
    }

    fn installed_game() -> (PathBuf, Game, Vec<crate::db::Character>) {
        let paks = PathBuf::from(crate::settings::Settings::load().game_paks_dir);
        let game = Game::open(&paks).unwrap();
        let locres = game
            .read_pak_file("Marvel/Content/Localization/Game/en/Game.locres")
            .unwrap();
        let chars = crate::db::build(&crate::db::parse_locres(&locres).unwrap(), game.skins());
        (paks, game, chars)
    }

    /// Every recolor in the installed game: base mesh found and materials
    /// matched. Run: cargo test survey -- --ignored --nocapture
    #[test]
    #[ignore]
    fn survey_retextures() {
        let (_, game, chars) = installed_game();
        let work = std::env::temp_dir().join("rivals_swapper_survey");
        let mut mesh_names: HashMap<String, Vec<String>> = HashMap::new();
        let (mut full, mut part, mut fail) = (0, 0, 0);
        for c in &chars {
            for s in c.alt_skins().filter(|s| s.retexture) {
                let _ = std::fs::remove_dir_all(&work);
                let res = retexture_source(&game, &work, &c.char_id, &s.id).and_then(|r| {
                    let mut matched = HashSet::new();
                    for (_, pkg) in &game.skins().meshes[&r.base_skin] {
                        if !mesh_names.contains_key(pkg) {
                            mesh_names.insert(
                                pkg.clone(),
                                names(&game.extract_package(pkg, &work.join("m"))?)?,
                            );
                        }
                        matched.extend(
                            material_renames(&mesh_names[pkg], &r.materials, false)
                                .into_values()
                                .filter(|v| v.starts_with('/')),
                        );
                    }
                    let missing: Vec<_> = r
                        .materials
                        .iter()
                        .filter(|(_, p)| !matched.contains(*p))
                        .map(|(k, _)| k.clone())
                        .collect();
                    Ok((r.base_skin, matched.len(), r.materials.len(), missing))
                });
                match res {
                    Ok((base, m, n, missing)) => {
                        if m == n {
                            full += 1
                        } else {
                            part += 1
                        }
                        println!(
                            "OK {} {} ({}) base {base}: {m}/{n} materials, unmatched {missing:?}",
                            c.name, s.id, s.name
                        );
                    }
                    Err(e) => {
                        fail += 1;
                        println!("FAIL {} {} ({}): {e:#}", c.name, s.id, s.name);
                    }
                }
            }
        }
        println!("SUMMARY full={full} partial={part} fail={fail}");
    }

    /// Full swaps against the installed game into a temp dir: a mesh skin, a
    /// recolor, and a multi-form hero. Each packed mod is reopened over the game:
    /// its mesh must win at the default skin's path, under the vanilla name.
    /// Run: cargo test real_swap -- --ignored --nocapture
    /// A cue whose parent is a numbered Python class (PyCue_HitImpact_10352101):
    /// packed as-is UAssetTool hashes the class wrongly; with the number spelled
    /// out every script import matches the game's own package.
    #[test]
    #[ignore]
    fn python_class_imports_survive_packing() {
        let paks = PathBuf::from(crate::settings::Settings::load().game_paks_dir);
        let game = Game::open(&paks).unwrap();
        let src =
            "/Game/Marvel/Characters/1035/1035302/Cues/103521/Cue_Scope_HitImpact_10352101_BP";
        let root = std::env::temp_dir().join("rivals_swapper_pyclass");
        let _ = std::fs::remove_dir_all(&root);
        for spell in [false, true] {
            let dir = root.join(spell.to_string());
            let content = dir.join("staging/Marvel/Content");
            let staged = stage(
                &game.extract_package(src, &dir.join("x")).unwrap(),
                &content,
                src,
            )
            .unwrap();
            if spell {
                assert_eq!(spell_out_script_import_numbers(&staged).unwrap(), 3);
            }
            command(crate::uassettool())
                .arg("create_mod_iostore")
                .arg(dir.join("t_9999999_P"))
                .arg(&content)
                .output()
                .unwrap();
            let utoc = dir.join("t_9999999_P.utoc");
            assert_eq!(game.script_imports_survive(src, &utoc, src).unwrap(), spell);
        }
    }

    /// The skin table points Venom's default row at Gummy Surprise's ChildBP:
    /// the two ChildBP names trade places in the packed table's name map.
    #[test]
    #[ignore]
    #[cfg(unix)]
    fn skin_table_swaps_childbp() {
        let paks = PathBuf::from(crate::settings::Settings::load().game_paks_dir);
        let game = Game::open(&paks).unwrap();
        let root = std::env::temp_dir().join("rivals_swapper_table");
        let _ = std::fs::remove_dir_all(&root);
        let pairs = [("1035001".to_string(), "1035302".to_string())];
        assert_eq!(
            write_skin_table(&game, &root.join("work"), &root, &pairs).unwrap(),
            1
        );
        let utoc = &mod_files(&root, SKIN_TABLE_MOD)[1];
        assert!(
            game.script_imports_survive(SKIN_TABLE, utoc, SKIN_TABLE)
                .unwrap()
        );
        let view = root.join("view");
        std::fs::create_dir_all(&view).unwrap();
        for f in std::fs::read_dir(&paks)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .chain(mod_files(&root, SKIN_TABLE_MOD))
        {
            std::os::unix::fs::symlink(&f, view.join(f.file_name().unwrap())).unwrap();
        }
        let index = |g: &Game, dir: &str, n: &str| {
            names(&g.extract_package(SKIN_TABLE, &root.join(dir)).unwrap())
                .unwrap()
                .iter()
                .position(|x| x == n)
                .unwrap()
        };
        let packed = Game::open(&view).unwrap();
        let (d, s) = (
            "/Game/Marvel/Characters/1035/1035001/1035001_ChildBP",
            "/Game/Marvel/Characters/1035/1035302/1035302_ChildBP",
        );
        assert_eq!(index(&game, "a", d), index(&packed, "b", s));
        assert_eq!(index(&game, "c", s), index(&packed, "d", d));
        // No pairs: the mod is gone.
        write_skin_table(&game, &root.join("work"), &root, &[]).unwrap();
        assert!(mod_files(&root, SKIN_TABLE_MOD).iter().all(|f| !f.exists()));
    }

    /// MVP swaps in the shared MVP table: Venom's default MVP id takes Gummy
    /// Surprise's special MVP row, and (separately) the default row plays Gummy
    /// Surprise's version of the default MVP.
    #[test]
    #[ignore]
    #[cfg(unix)]
    fn mvp_table_swaps() {
        let paks = PathBuf::from(crate::settings::Settings::load().game_paks_dir);
        let game = Game::open(&paks).unwrap();
        let root = std::env::temp_dir().join("rivals_swapper_mvp");
        let _ = std::fs::remove_dir_all(&root);
        let mvps = crate::db::mvps(&game, &root.join("list")).unwrap();
        let sequence = |id: &str| mvps.iter().find(|m| m.id == id).unwrap().package.clone();
        let index = |g: &Game, dir: &str, n: &str| {
            names(&g.extract_package(MVP_TABLE, &root.join(dir)).unwrap())
                .unwrap()
                .iter()
                .position(|x| x == n)
                .unwrap()
        };
        let cases = [
            (
                MvpChoice::Special {
                    default_id: "1035001301".into(),
                    mvp_id: "1035302306".into(),
                    default_skin: "1035001".into(),
                    skins: vec!["1035304".into(), "1035302".into()],
                },
                "1035001301".to_string(),
                "1035302306".to_string(),
            ),
            (
                MvpChoice::SkinVersion {
                    default_sequence: sequence("1035001301"),
                    skin_sequence: sequence("1035302301"),
                },
                sequence("1035001301"),
                sequence("1035302301"),
            ),
        ];
        for (i, (choice, a, b)) in cases.into_iter().enumerate() {
            let out = root.join(i.to_string());
            assert_eq!(
                write_mvp_table(&game, &out.join("work"), &out, &[choice]).unwrap(),
                1
            );
            let utoc = &mod_files(&out, MVP_TABLE_MOD)[1];
            assert!(
                game.script_imports_survive(MVP_TABLE, utoc, MVP_TABLE)
                    .unwrap()
            );
            let view = out.join("view");
            std::fs::create_dir_all(&view).unwrap();
            for f in std::fs::read_dir(&paks)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .chain(mod_files(&out, MVP_TABLE_MOD))
            {
                std::os::unix::fs::symlink(&f, view.join(f.file_name().unwrap())).unwrap();
            }
            let packed = Game::open(&view).unwrap();
            assert_eq!(
                index(&game, "o1", &a),
                index(&packed, &format!("p{i}a"), &b)
            );
            assert_eq!(
                index(&game, "o2", &b),
                index(&packed, &format!("p{i}b"), &a)
            );
            if i == 0 {
                // The row the default MVP id now names is the special one, with an
                // entry for the default skin.
                let table = packed
                    .extract_package(MVP_TABLE, &root.join("row"))
                    .unwrap();
                let (names, data) = (
                    names(&table).unwrap(),
                    std::fs::read(table.with_extension("uexp")).unwrap(),
                );
                let row = &data[table_row(&names, &data, "1035001301").unwrap()];
                let has = |id: &str| {
                    row.windows(fstring(id).len())
                        .any(|w| w == fstring(id).as_slice())
                };
                assert!(
                    row.len() < 1000,
                    "the default row is far longer: {}",
                    row.len()
                );
                assert!(has("1035001") && !has("1035302"));
            }
        }
    }

    /// Unticking sound effects keeps the default skin's sounds.
    #[test]
    #[ignore]
    fn swap_without_sounds() {
        let (_, game, chars) = installed_game();
        let c = chars.iter().find(|c| c.char_id == "1048").unwrap();
        let skin = c.skins.iter().find(|s| s.id == "1048304").unwrap();
        let out = std::env::temp_dir().join("rivals_swapper_nosound");
        let _ = std::fs::remove_dir_all(&out);
        for sounds in [true, false] {
            let lines = std::cell::RefCell::new(vec![]);
            create(
                &game,
                &out.join("work"),
                &out,
                c,
                skin,
                SwapOptions {
                    sounds,
                    effects: false,
                    mvp: false,
                },
                &|m| lines.borrow_mut().push(m),
            )
            .unwrap();
            assert_eq!(lines.borrow().iter().any(|l| l.contains("Sounds:")), sounds);
        }
    }

    #[test]
    #[ignore]
    #[cfg(unix)]
    fn real_swap() {
        let (paks, game, chars) = installed_game();
        let root = std::env::temp_dir().join("rivals_swapper_swap");
        let _ = std::fs::remove_dir_all(&root);
        for (hero, skin_id, forms) in [
            ("1048", "1048301", 1),
            ("1048", "1048100", 1),
            ("1048", "1048304", 1),
            ("1035", "1035302", 1),
            ("1011", "1011300", 3),
        ] {
            let c = chars.iter().find(|c| c.char_id == hero).unwrap();
            let skin = c.skins.iter().find(|s| s.id == skin_id).unwrap();
            let out = root.join(skin_id);
            let t = std::time::Instant::now();
            let rec = create(
                &game,
                &out.join("work"),
                &out,
                c,
                skin,
                SwapOptions {
                    sounds: true,
                    effects: true,
                    mvp: true,
                },
                &|m| println!("{m}"),
            )
            .unwrap();
            println!("{} {} took {:?}", c.name, skin.name, t.elapsed());

            // Reopen the packed mod next to links to the game's containers.
            let view = out.join("view");
            std::fs::create_dir_all(&view).unwrap();
            for f in std::fs::read_dir(&paks)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .chain(mod_files(&out, &rec.mod_name))
            {
                if f.exists() {
                    std::os::unix::fs::symlink(&f, view.join(f.file_name().unwrap())).unwrap();
                }
            }
            let packed = Game::open(&view).unwrap();
            assert_eq!(rec.meshes.len(), forms, "{:?}", rec.meshes);
            for (form, target) in &rec.meshes {
                assert!(
                    target.starts_with(&format!(
                        "/Game/Marvel/Characters/{hero}/{}/",
                        c.default_skin_id
                    )),
                    "{target}"
                );
                let file = packed
                    .extract_package(target, &out.join(format!("check{form}")))
                    .unwrap();
                // retoc's re-extraction writes a short FolderName; the object name must match.
                assert_eq!(
                    package_identity(&file).unwrap().1,
                    target.rsplit('/').next().unwrap()
                );
                let names = names(&file).unwrap();
                let own = names
                    .iter()
                    .filter(|n| n.contains(&format!("/{skin_id}/")) && n.contains("/MI_"))
                    .count();
                println!(
                    "  form {form}: {target} now uses {own} of {}'s materials",
                    skin.name
                );
                assert!(own > 0, "{names:?}");
            }
            // Sound tables: a skin with its own sound events plays them from the
            // default skin's table path.
            if game.skins().sound_tables.contains_key(skin_id) {
                let target = &game.skins().sound_tables[&c.default_skin_id]["SoundTable"];
                let file = packed.extract_package(target, &out.join("sound")).unwrap();
                let own = names(&file)
                    .unwrap()
                    .iter()
                    .filter(|n| n.contains(&format!("/WwiseEvents/Characters/{hero}/{skin_id}/")))
                    .count();
                println!(
                    "  sounds: {target} now plays {own} of {}'s own events",
                    skin.name
                );
                assert!(
                    own > 0 || skin_id != "1048304",
                    "Psychedelic Pulse has its own sounds"
                );
                assert_eq!(
                    package_identity(&file).unwrap().1,
                    target.rsplit('/').next().unwrap()
                );
            }
            // Effects: each swapped cue reads back at the default path with every
            // script import (Python classes included) exactly as in the game's own.
            let cues = swappable_cues(&game, &out.join("cues"), skin_id, &c.default_skin_id);
            for (src, target) in &cues {
                let file = packed.extract_package(target, &out.join("cue")).unwrap();
                assert!(
                    names(&file)
                        .unwrap()
                        .iter()
                        .any(|n| n.contains(&format!("/{skin_id}/"))),
                    "{target}"
                );
                assert!(
                    game.script_imports_survive(src, Path::new(&rec.utoc_path), target)
                        .unwrap(),
                    "{target}"
                );
            }
            println!("  effects: {} cues", cues.len());
            if skin_id == "1035302" {
                assert!(!cues.is_empty());
                // An ability montage's notify override, packed into the mod.
                let montage = "/Game/Marvel/Characters/1035/1035001/Animations/103511_Attack01_MT";
                assert!(
                    game.script_imports_survive(montage, Path::new(&rec.utoc_path), montage)
                        .unwrap()
                );
            }
            // Lobby models: every form the default skin has a lobby model for.
            let lobby = &game.skins().lobby[&c.default_skin_id];
            for (form, target) in lobby {
                let file = packed
                    .extract_package(target, &out.join(format!("lobby{form}")))
                    .unwrap();
                assert_eq!(
                    package_identity(&file).unwrap().1,
                    target.rsplit('/').next().unwrap()
                );
                let names = names(&file).unwrap();
                let own = names
                    .iter()
                    .filter(|n| {
                        n.contains(&format!("/{skin_id}/Materials/")) && n.contains("/Lobby/")
                    })
                    .count();
                println!(
                    "  lobby form {form}: {target} now uses {own} of {}'s lobby materials",
                    skin.name
                );
                assert!(own > 0, "{names:?}");
            }
            assert!(
                mod_files(&out, &rec.mod_name)
                    .iter()
                    .skip(1)
                    .all(|f| f.exists())
            );
        }
    }

    /// (FolderName, name of the top-level export) of a legacy .uasset.
    fn package_identity(uasset: &Path) -> Result<(String, String)> {
        let raw = std::fs::read(uasset)?;
        let pos = summary_positions(&raw)?;
        let folder = &raw[pos["FolderName"] + 4..];
        let folder =
            String::from_utf8(folder[..folder.iter().position(|b| *b == 0).unwrap()].to_vec())?;
        let names = name_entries(&raw, &pos)?;
        // The asset itself is the top-level export (OuterIndex 0, at +0x0C).
        let first = i32_at(&raw, pos["ExportOffset"])? as usize;
        let count = i32_at(&raw, pos["ExportCount"])? as usize;
        let e = (0..count)
            .map(|i| first + i * 96)
            .find(|e| i32_at(&raw, e + 0x0C).is_ok_and(|o| o == 0))
            .context("no top-level export")?;
        let (idx, num) = (i32_at(&raw, e + 0x10)? as usize, i32_at(&raw, e + 0x14)?);
        let base = &names[idx].0;
        Ok((
            folder,
            if num > 0 {
                format!("{base}_{}", num - 1)
            } else {
                base.clone()
            },
        ))
    }
}

/// Performance budget (see PERF.md): the database build and a whole swap job
/// (open the game, swap a skin with every extra, rewrite the table mods) stay
/// well under these on the installed game. Roughly 2.4 s and 4.7 s on the
/// machine they were measured on; budgets are about twice that.
#[cfg(test)]
#[test]
#[ignore]
fn perf_budget() {
    use std::time::{Duration, Instant};
    let paks = PathBuf::from(crate::settings::Settings::load().game_paks_dir);
    let root = PathBuf::from("target/perf_budget");
    let _ = std::fs::remove_dir_all(&root);
    let game = Game::open(&paks).unwrap();
    let t = Instant::now();
    let chars = crate::db::build_and_cache(&game, &root.join("db.json"), "perf").unwrap();
    let build = t.elapsed();
    drop(game);
    let c = chars.iter().find(|c| c.char_id == "1035").unwrap();
    let skin = c.skins.iter().find(|s| s.id == "1035302").unwrap();
    let t = Instant::now();
    let game = Game::open(&paks).unwrap();
    let options = SwapOptions {
        sounds: true,
        effects: true,
        mvp: true,
    };
    create(&game, &root.join("work"), &root, c, skin, options, &|_| {}).unwrap();
    let tables = root.join("tables");
    write_skin_table(
        &game,
        &tables,
        &root,
        &[("1035001".into(), "1035302".into())],
    )
    .unwrap();
    write_mvp_table(&game, &tables, &root, &[]).unwrap();
    write_gallery_table(&game, &tables, &root, &[]).unwrap();
    write_emote_tables(&game, &tables, &root, &[]).unwrap();
    let job = t.elapsed();
    let _ = std::fs::remove_dir_all(&root);
    println!("database build {build:?}, swap job {job:?}");
    assert!(
        build < Duration::from_secs(5),
        "database build took {build:?}"
    );
    assert!(job < Duration::from_secs(9), "swap job took {job:?}");
}

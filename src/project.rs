//! Stonecutter project discovery and Gradle configuration parsing.
//!
//! Discovers Stonecutter setup from `settings.gradle[.kts]`, `stonecutter.gradle[.kts]`,
//! `build.gradle[.kts]`, and `versions/*` directories without requiring Gradle daemon access.

use std::collections::{BTreeMap, HashMap};

use openidea_plugin::{Location, Position, Project, Range};

use crate::version::Version;

/// Where an identifier or version was declared in the Gradle scripts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolDecl {
    pub name: String,
    pub location: Location,
}

/// One version node in a Stonecutter project (e.g. `1.21.4` or `1.21.4-fabric`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionNode {
    /// Subproject directory / project name (e.g. `1.21.4-fabric` or `1.21.4`).
    pub project: String,
    /// Semantic / Minecraft version string (e.g. `1.21.4`).
    pub version: String,
    /// Parsed version if valid.
    pub parsed: Option<Version>,
    /// Optional branch id (e.g. `fabric`, `neoforge`).
    pub branch: Option<String>,
    /// Per-version constants (e.g. `fabric = true`, `forge = false`).
    pub constants: BTreeMap<String, bool>,
    /// Per-version dependency targets (e.g. `minecraft = 1.21.4`, `fabric-api = 0.110.0`).
    pub targets: BTreeMap<String, String>,
    /// Per-version swaps (`name -> replacement`).
    pub swaps: BTreeMap<String, String>,
    /// Declaration location in `settings.gradle[.kts]`.
    pub decl: Option<Location>,
}

/// Complete discovered Stonecutter configuration for an OpenIDEA workspace project.
#[derive(Clone, Debug, Default)]
pub struct StonecutterProject {
    /// Absolute project root path.
    pub root: String,
    /// Whether this project uses Stonecutter.
    pub is_stonecutter: bool,
    /// Path to `stonecutter.gradle.kts` or `stonecutter.gradle` if found.
    pub controller_file: Option<String>,
    /// Path to `settings.gradle.kts` or `settings.gradle` if found.
    pub settings_file: Option<String>,
    /// Path to `build.gradle.kts` or `build.gradle` if found.
    pub build_file: Option<String>,
    /// Currently active version project name (from `stonecutter active "..."`).
    pub active: Option<String>,
    /// Location of the `active` directive in `stonecutter.gradle[.kts]`.
    pub active_location: Option<Location>,
    /// VCS version (from `vcsVersion = "..."` in `settings.gradle[.kts]`).
    pub vcs: Option<String>,
    /// Location of `vcsVersion`.
    pub vcs_location: Option<Location>,
    /// All configured versions, ordered by semantic version then project name.
    pub versions: Vec<VersionNode>,
    /// Global/active constants (`name -> bool`).
    pub constants: BTreeMap<String, bool>,
    /// Global/active targets/dependencies (`name -> version string`).
    pub targets: BTreeMap<String, String>,
    /// Global/active swaps (`name -> replacement`).
    pub swaps: BTreeMap<String, String>,
    /// Named replacements (`name -> description/pattern`).
    pub replacements: BTreeMap<String, String>,
    /// Implicit version target name (defaults to `"minecraft"`).
    pub implicit_target: String,
    /// Declaration locations for Go-to-Definition (`"const:foo"`, `"swap:bar"`, `"dep:baz"`, `"repl:qux"`).
    pub decls: HashMap<String, Location>,
}

impl StonecutterProject {
    /// Returns the currently active version node, falling back to VCS or the first version.
    pub fn active_node(&self) -> Option<&VersionNode> {
        if let Some(ref active) = self.active
            && let Some(node) = self.versions.iter().find(|v| &v.project == active || &v.version == active)
        {
            return Some(node);
        }
        if let Some(ref vcs) = self.vcs
            && let Some(node) = self.versions.iter().find(|v| &v.project == vcs || &v.version == vcs)
        {
            return Some(node);
        }
        self.versions.first()
    }

    /// Returns the active Minecraft/implicit version string if known.
    pub fn active_version_str(&self) -> Option<&str> {
        self.active_node()
            .map(|n| n.version.as_str())
            .or(self.active.as_deref())
            .or(self.vcs.as_deref())
    }

    /// Builds a `VersionNode` snapshot for a specific version (merging project defaults with node overrides).
    pub fn effective_constants(&self, node: &VersionNode) -> BTreeMap<String, bool> {
        let mut map = self.constants.clone();
        for (k, v) in &node.constants {
            map.insert(k.clone(), *v);
        }
        map
    }

    pub fn effective_targets(&self, node: &VersionNode) -> BTreeMap<String, String> {
        let mut map = self.targets.clone();
        map.insert(self.implicit_target.clone(), node.version.clone());
        map.insert("minecraft".to_string(), node.version.clone());
        for (k, v) in &node.targets {
            map.insert(k.clone(), v.clone());
        }
        map
    }

    /// Scans an OpenIDEA `Project` for Stonecutter configuration files.
    pub fn discover(project: &Project) -> Self {
        let Ok(root) = project.root() else {
            return Self {
                implicit_target: "minecraft".to_string(),
                ..Default::default()
            };
        };
        let mut sc = Self {
            root: root.clone(),
            implicit_target: "minecraft".to_string(),
            ..Default::default()
        };

        let settings_candidates = ["settings.gradle.kts", "settings.gradle"];
        for rel in settings_candidates {
            let full = join_path(&root, rel);
            if let Ok(text) = project.read_file(&full) {
                sc.settings_file = Some(full.clone());
                parse_settings(&mut sc, &full, &text);
                break;
            }
        }

        let controller_candidates = ["stonecutter.gradle.kts", "stonecutter.gradle"];
        for rel in controller_candidates {
            let full = join_path(&root, rel);
            if let Ok(text) = project.read_file(&full) {
                sc.is_stonecutter = true;
                sc.controller_file = Some(full.clone());
                parse_controller(&mut sc, &full, &text);
                break;
            }
        }

        let build_candidates = ["build.gradle.kts", "build.gradle"];
        for rel in build_candidates {
            let full = join_path(&root, rel);
            if let Ok(text) = project.read_file(&full) {
                sc.build_file = Some(full.clone());
                parse_build_script(&mut sc, &full, &text);
                break;
            }
        }

        // Also check `versions/*/gradle.properties` to discover version folders and per-version properties.
        if let Ok(files) = project.find_files("versions/*/gradle.properties", 128) {
            for file in files {
                if let Some(ver_dir) = extract_version_dir(&file) {
                    if let Ok(props) = project.read_file(&file) {
                        apply_version_properties(&mut sc, &ver_dir, &props);
                    }
                }
            }
        }

        // Fallback: if `active` was found in `stonecutter.gradle[.kts]` and not in `versions`, add it.
        if let Some(ref active) = sc.active
            && !active.is_empty()
            && !sc.versions.iter().any(|v| &v.project == active)
        {
            sc.add_version(active.clone(), infer_version_part(active), None, sc.active_location.clone());
        }
        if let Some(ref vcs) = sc.vcs
            && !vcs.is_empty()
            && !sc.versions.iter().any(|v| &v.project == vcs)
        {
            sc.add_version(vcs.clone(), infer_version_part(vcs), None, sc.vcs_location.clone());
        }

        // Sort versions by parsed semantic version, then by project name.
        sc.versions.sort_by(|a, b| match (&a.parsed, &b.parsed) {
            (Some(va), Some(vb)) => va.cmp(vb).then_with(|| a.project.cmp(&b.project)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.project.cmp(&b.project),
        });

        // Populate loader constants automatically if version names carry a loader suffix (e.g. `1.21.1-fabric`).
        populate_inferred_constants(&mut sc);

        // Populate active target into global targets.
        if let Some(active_ver) = sc.active_version_str().map(str::to_string) {
            sc.targets
                .entry(sc.implicit_target.clone())
                .or_insert_with(|| active_ver.clone());
            sc.targets.entry("minecraft".to_string()).or_insert(active_ver);
        }

        sc
    }

    fn add_version(&mut self, project: String, version: String, branch: Option<String>, decl: Option<Location>) {
        if project.is_empty() {
            return;
        }
        if let Some(existing) = self.versions.iter_mut().find(|v| v.project == project) {
            if existing.decl.is_none() {
                existing.decl = decl;
            }
            if existing.branch.is_none() {
                existing.branch = branch;
            }
            return;
        }
        let parsed = Version::parse(&version).ok();
        self.versions.push(VersionNode {
            project,
            version,
            parsed,
            branch,
            constants: BTreeMap::new(),
            targets: BTreeMap::new(),
            swaps: BTreeMap::new(),
            decl,
        });
    }
}

pub fn join_path(root: &str, rel: &str) -> String {
    let trimmed = root.trim_end_matches(['/', '\\']);
    if root.contains('\\') && !root.contains('/') {
        format!("{trimmed}\\{}", rel.replace('/', "\\"))
    } else {
        format!("{trimmed}/{rel}")
    }
}

fn infer_version_part(project_name: &str) -> String {
    if Version::parse(project_name).is_ok() {
        return project_name.to_string();
    }
    if let Some((left, _)) = project_name.split_once('-')
        && Version::parse(left).is_ok()
    {
        return left.to_string();
    }
    project_name.to_string()
}

fn extract_version_dir(path: &str) -> Option<String> {
    let normalized = path.replace('\\', "/");
    let after = normalized.split("/versions/").nth(1)?;
    let dir = after.split('/').next()?;
    if dir.is_empty() || dir == "gradle.properties" {
        None
    } else {
        Some(dir.to_string())
    }
}

fn apply_version_properties(sc: &mut StonecutterProject, ver_dir: &str, props: &str) {
    let mut mc_ver: Option<String> = None;
    let mut extra_targets = BTreeMap::new();
    for line in props.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=').or_else(|| trimmed.split_once(':')) else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        match key {
            "minecraft_version" | "mc_version" | "minecraft" | "stonecutter.minecraft" => {
                mc_ver = Some(val.to_string());
            }
            _ => {
                if let Some(dep_name) = key.strip_suffix("_version") {
                    if Version::parse(val).is_ok() {
                        extra_targets.insert(dep_name.replace('_', "-"), val.to_string());
                    }
                }
            }
        }
    }

    let version = mc_ver.unwrap_or_else(|| infer_version_part(ver_dir));
    sc.add_version(ver_dir.to_string(), version, None, None);
    if let Some(node) = sc.versions.iter_mut().find(|v| v.project == ver_dir) {
        for (k, v) in extra_targets {
            node.targets.entry(k).or_insert(v);
        }
    }
}

fn populate_inferred_constants(sc: &mut StonecutterProject) {
    let known_loaders = ["fabric", "forge", "neoforge", "quilt", "paper", "spigot", "velocity", "sponge"];
    let mut seen_loaders = Vec::new();
    for node in &sc.versions {
        let lower = node.project.to_ascii_lowercase();
        for loader in known_loaders {
            if lower.contains(loader) || node.branch.as_deref() == Some(loader) {
                if !seen_loaders.contains(&loader) {
                    seen_loaders.push(loader);
                }
            }
        }
    }
    for loader in seen_loaders {
        for node in &mut sc.versions {
            let lower = node.project.to_ascii_lowercase();
            let has = lower.contains(loader) || node.branch.as_deref() == Some(loader);
            node.constants.entry(loader.to_string()).or_insert(has);
        }
        if let Some(active) = sc.active_node().cloned() {
            if let Some(&val) = active.constants.get(loader) {
                sc.constants.entry(loader.to_string()).or_insert(val);
            }
        }
    }
}

fn line_location(path: &str, line_idx: usize, col_start: usize, col_end: usize) -> Location {
    Location {
        path: path.to_string(),
        range: Range::new(
            Position::new(line_idx as u32, col_start as u32),
            Position::new(line_idx as u32, col_end as u32),
        ),
    }
}

/// Extracts all double-quoted or single-quoted string literals from a slice of text,
/// returning `(start_col, end_col, value)`.
fn extract_quoted_strings(line: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            let mut val = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    val.push(bytes[i + 1] as char);
                    i += 2;
                } else if bytes[i] == quote {
                    out.push((start, i + 1, val));
                    i += 1;
                    break;
                } else {
                    val.push(bytes[i] as char);
                    i += 1;
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Parses `settings.gradle[.kts]` for `dev.kikugie.stonecutter`, `vcsVersion`, `versions(...)`, `vers(...)`.
pub fn parse_settings(sc: &mut StonecutterProject, path: &str, text: &str) {
    if text.contains("dev.kikugie.stonecutter") || text.contains("stonecutter") {
        sc.is_stonecutter = true;
    }

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line = strip_line_comment(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // vcsVersion = "1.21.4" or vcsVersion.set("1.21.4") or vcsVersion "1.21.4"
        if let Some(pos) = trimmed.find("vcsVersion") {
            let after = &trimmed[pos + "vcsVersion".len()..];
            let strings = extract_quoted_strings(after);
            if let Some((s, e, val)) = strings.first() {
                sc.vcs = Some(val.clone());
                let base_col = line.find("vcsVersion").unwrap_or(0) + "vcsVersion".len();
                let loc = line_location(path, line_idx, base_col + s, base_col + e);
                sc.vcs_location = Some(loc.clone());
                sc.decls.insert(format!("version:{val}"), loc);
            }
        }

        // versions("1.20.1", "1.20.4", "1.21.1") or versions '1.20.1', '1.21.1'
        if let Some(pos) = find_call(trimmed, "versions") {
            let after = &trimmed[pos + "versions".len()..];
            let base_col = line.find("versions").unwrap_or(0) + "versions".len();
            for (s, e, val) in extract_quoted_strings(after) {
                let loc = line_location(path, line_idx, base_col + s, base_col + e);
                sc.decls.insert(format!("version:{val}"), loc.clone());
                let ver_part = infer_version_part(&val);
                sc.add_version(val, ver_part, None, Some(loc));
            }
        }

        // vers("1.21.1-fabric", "1.21.1")
        if let Some(pos) = find_call(trimmed, "vers") {
            let after = &trimmed[pos + "vers".len()..];
            let base_col = line.find("vers").unwrap_or(0) + "vers".len();
            let strings = extract_quoted_strings(after);
            if strings.len() >= 2 {
                let (s, e, ref proj) = strings[0];
                let (_, _, ref ver) = strings[1];
                let loc = line_location(path, line_idx, base_col + s, base_col + e);
                sc.decls.insert(format!("version:{proj}"), loc.clone());
                sc.add_version(proj.clone(), ver.clone(), None, Some(loc));
            }
        }
    }
}

/// Parses `stonecutter.gradle[.kts]` for `active`, `constants`, `swaps`, `dependencies`, `replacements`.
pub fn parse_controller(sc: &mut StonecutterProject, path: &str, text: &str) {
    for (line_idx, raw_line) in text.lines().enumerate() {
        let line = strip_line_comment(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // stonecutter active "1.21.4" / sc active "1.21.4" / stonecutter.active("1.21.4")
        if let Some(active_pos) = find_active_directive(trimmed) {
            let after = &trimmed[active_pos..];
            let strings = extract_quoted_strings(after);
            if let Some((s, e, val)) = strings.first() {
                if !val.contains('/') && !val.contains('\\') {
                    sc.active = Some(val.clone());
                    let base_col = line.len() - trimmed.len() + active_pos;
                    sc.active_location = Some(line_location(path, line_idx, base_col + s, base_col + e));
                }
            }
        }
    }

    parse_build_script(sc, path, text);
}

/// Parses `build.gradle[.kts]` or `stonecutter.gradle[.kts]` for Stonecutter DSL declarations:
/// `const(...)`, `constants[...]`, `swap(...)`, `swaps[...]`, `dependency(...)`, `dependencies[...]`,
/// `replacements.string/regex(..., id = "...")`, `parameters { ... }`.
pub fn parse_build_script(sc: &mut StonecutterProject, path: &str, text: &str) {
    for (line_idx, raw_line) in text.lines().enumerate() {
        let line = strip_line_comment(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // const("name", true/false) or constants["name"] = true/false or constants.put("name", true)
        if trimmed.contains("const(")
            || trimmed.contains("constants[")
            || trimmed.contains("constants.put(")
            || trimmed.contains("constants.match(")
        {
            let strings = extract_quoted_strings(line);
            if let Some((s, e, name)) = strings.first() {
                let val = if line.contains("false") {
                    false
                } else {
                    true
                };
                sc.constants.insert(name.clone(), val);
                sc.decls
                    .insert(format!("const:{name}"), line_location(path, line_idx, *s, *e));
            }
        }

        // swap("name", "value") or swaps["name"] = "value" or swaps.put("name", "value")
        if trimmed.contains("swap(") || trimmed.contains("swaps[") || trimmed.contains("swaps.put(") {
            let strings = extract_quoted_strings(line);
            if let Some((s, e, name)) = strings.first() {
                let replacement = strings.get(1).map(|(_, _, v)| v.clone()).unwrap_or_default();
                sc.swaps.insert(name.clone(), replacement);
                sc.decls
                    .insert(format!("swap:{name}"), line_location(path, line_idx, *s, *e));
            }
        }

        // dependency("name", "1.2.3") or dependencies["name"] = "1.2.3" (only inside stonecutter context or explicit)
        if trimmed.contains("dependency(")
            || trimmed.contains("stonecutter.dependencies[")
            || trimmed.contains("sc.dependencies[")
            || trimmed.contains("dependencies.put(")
        {
            let strings = extract_quoted_strings(line);
            if strings.len() >= 2 {
                let (s, e, ref name) = strings[0];
                let (_, _, ref ver) = strings[1];
                sc.targets.insert(name.clone(), ver.clone());
                sc.decls
                    .insert(format!("dep:{name}"), line_location(path, line_idx, s, e));
            }
        }

        // replacements.string(current.parsed >= "1.21", "id") or id = "name"
        if trimmed.contains("replacements.") || trimmed.contains("replace(") {
            let strings = extract_quoted_strings(line);
            if let Some((s, e, name)) = strings.first() {
                if is_valid_identifier(name) {
                    let detail = strings.get(1).map(|(_, _, v)| v.clone()).unwrap_or_default();
                    sc.replacements.insert(name.clone(), detail);
                    sc.decls
                        .insert(format!("repl:{name}"), line_location(path, line_idx, *s, *e));
                }
            }
        }
    }
}

fn find_call(line: &str, name: &str) -> Option<usize> {
    let mut start = 0;
    while let Some(rel) = line[start..].find(name) {
        let pos = start + rel;
        let before_ok = pos == 0 || !line.as_bytes()[pos - 1].is_ascii_alphanumeric();
        let after = pos + name.len();
        let after_ok = after < line.len()
            && matches!(line.as_bytes()[after], b'(' | b' ' | b'\t');
        if before_ok && after_ok {
            return Some(pos);
        }
        start = after;
    }
    None
}

fn find_active_directive(trimmed: &str) -> Option<usize> {
    for pat in ["stonecutter active ", "sc active ", "stonecutter.active(", "sc.active("] {
        if let Some(pos) = trimmed.find(pat) {
            return Some(pos + pat.len());
        }
    }
    None
}

fn strip_line_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_single || in_double => i += 2,
            b'\'' if !in_double => {
                in_single = !in_single;
                i += 1;
            }
            b'"' if !in_single => {
                in_double = !in_double;
                i += 1;
            }
            b'/' if !in_single && !in_double && i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                return &line[..i];
            }
            _ => i += 1,
        }
    }
    line
}

pub fn is_valid_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

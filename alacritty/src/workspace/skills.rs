//! Skills manager backend: discovery of `SKILL.md` skills in the folders jcode loads,
//! frontmatter parsing, enable/disable (moving between `skills/` and `skills-disabled/`),
//! install from a folder or a git checkout, and a "New skill" template.
//!
//! jcode loads (from its own help text):
//! - `~/.jcode/skills/<name>/SKILL.md` (global)
//! - `./.jcode/skills/<name>/SKILL.md` (project)
//! - `./.claude/skills/<name>/SKILL.md` (compatibility)
//! - `.agents/skills` (compatibility)
//!
//! jcode has no per-skill disable key, so disabling moves the folder to a sibling
//! `skills-disabled/` directory that jcode does not scan. Nothing here executes skill code.

use std::path::{Path, PathBuf};

use crate::workspace::jconfig;
use crate::workspace::tokens::estimate_tokens;

/// Max bytes of SKILL.md read for listing.
const HEAD_BYTES: usize = 64 * 1024;
/// Copy limits for installs.
pub const MAX_COPY_FILES: usize = 4_000;
pub const MAX_COPY_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    Global,
    Project,
    Compat,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Compat => "compat",
        }
    }
}

/// One folder jcode scans for skills.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillRoot {
    pub scope: Scope,
    /// `.../skills`
    pub dir: PathBuf,
}

impl SkillRoot {
    /// Sibling folder holding disabled skills: `.../skills-disabled`.
    pub fn disabled_dir(&self) -> PathBuf {
        disabled_dir_for(&self.dir)
    }
}

pub fn disabled_dir_for(skills_dir: &Path) -> PathBuf {
    let name = skills_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "skills".into());
    skills_dir.with_file_name(format!("{name}-disabled"))
}

/// Skill folders for the global home and an optional project.
pub fn roots(project: Option<&Path>) -> Vec<SkillRoot> {
    let mut out = Vec::new();
    if let Some(h) = jconfig::jcode_home() {
        out.push(SkillRoot { scope: Scope::Global, dir: h.join("skills") });
    }
    if let Some(h) = home::home_dir() {
        out.push(SkillRoot { scope: Scope::Compat, dir: h.join(".agents").join("skills") });
    }
    if let Some(p) = project {
        out.push(SkillRoot { scope: Scope::Project, dir: p.join(".jcode").join("skills") });
        out.push(SkillRoot { scope: Scope::Compat, dir: p.join(".claude").join("skills") });
        out.push(SkillRoot { scope: Scope::Compat, dir: p.join(".agents").join("skills") });
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    /// Raw frontmatter text (between the `---` fences).
    pub raw: String,
}

/// Parse YAML frontmatter at the top of a SKILL.md. Tolerates CRLF, a BOM, and invalid YAML
/// (falls back to `key: value` lines).
pub fn parse_frontmatter(text: &str) -> Option<(Frontmatter, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rest = text.strip_prefix("---")?;
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n'))?;
    let mut end = None;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            end = Some((offset, offset + line.len()));
            break;
        }
        offset += line.len();
    }
    let (fm_end, body_start) = end?;
    let raw = &rest[..fm_end];
    let body = &rest[body_start..];
    let mut fm = Frontmatter { raw: raw.to_string(), ..Default::default() };
    if let Ok(serde_yaml::Value::Mapping(map)) = serde_yaml::from_str::<serde_yaml::Value>(raw) {
        let get = |k: &str| {
            map.get(serde_yaml::Value::String(k.into())).and_then(|v| match v {
                serde_yaml::Value::String(s) => Some(s.trim().to_string()),
                serde_yaml::Value::Number(n) => Some(n.to_string()),
                serde_yaml::Value::Bool(b) => Some(b.to_string()),
                _ => None,
            })
        };
        fm.name = get("name");
        fm.description = get("description");
    } else {
        for line in raw.lines() {
            if let Some((k, v)) = line.split_once(':') {
                let v = v.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
                match k.trim() {
                    "name" if !v.is_empty() => fm.name = Some(v),
                    "description" if !v.is_empty() => fm.description = Some(v),
                    _ => {},
                }
            }
        }
    }
    fm.name = fm.name.filter(|s| !s.is_empty());
    fm.description = fm.description.filter(|s| !s.is_empty());
    Some((fm, body))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    /// Display name (frontmatter `name`, else folder name).
    pub name: String,
    pub description: String,
    pub scope: Scope,
    pub enabled: bool,
    /// Skill folder.
    pub dir: PathBuf,
    /// Root `skills` folder it belongs to (even when disabled).
    pub root: PathBuf,
    /// Est. tokens jcode lists in the system prompt every turn (name + description).
    pub listing_tokens: usize,
    /// Est. tokens of the full SKILL.md when the skill is loaded.
    pub body_tokens: usize,
    pub has_frontmatter: bool,
}

/// Read one skill folder (background thread).
pub fn read_skill(dir: &Path, root: &Path, scope: Scope, enabled: bool) -> Option<Skill> {
    let file = dir.join("SKILL.md");
    let meta = std::fs::metadata(&file).ok()?;
    let head = jconfig::read_head(&file, HEAD_BYTES)?;
    let folder = dir.file_name()?.to_string_lossy().into_owned();
    let (name, description, has_fm) = match parse_frontmatter(&head) {
        Some((fm, _)) => (fm.name.unwrap_or_else(|| folder.clone()), fm.description.unwrap_or_default(), true),
        None => (folder.clone(), String::new(), false),
    };
    let listing_tokens = estimate_tokens(name.chars().count() + description.chars().count());
    // Size on disk is bytes; for mostly-ASCII markdown that is the char count. Label "est.".
    let body_tokens = estimate_tokens(meta.len() as usize);
    Some(Skill {
        name,
        description,
        scope,
        enabled,
        dir: dir.to_path_buf(),
        root: root.to_path_buf(),
        listing_tokens,
        body_tokens,
        has_frontmatter: has_fm,
    })
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    v.sort();
    v
}

/// Every skill (enabled and disabled) under `roots`. Background thread only.
pub fn scan(roots: &[SkillRoot]) -> Vec<Skill> {
    let mut out = Vec::new();
    let mut seen_dirs = std::collections::HashSet::new();
    for root in roots {
        let key = crate::workspace::projects::path_key(&root.dir);
        if !seen_dirs.insert(key) {
            continue;
        }
        for d in subdirs(&root.dir) {
            if let Some(s) = read_skill(&d, &root.dir, root.scope, true) {
                out.push(s);
            }
        }
        for d in subdirs(&root.disabled_dir()) {
            if let Some(s) = read_skill(&d, &root.dir, root.scope, false) {
                out.push(s);
            }
        }
    }
    out.sort_by(|a, b| (a.scope, a.name.to_ascii_lowercase()).cmp(&(b.scope, b.name.to_ascii_lowercase())));
    out
}

/// Enable or disable a skill by moving its folder. Returns the new folder.
pub fn set_enabled(skill_dir: &Path, root: &Path, enable: bool) -> Result<PathBuf, String> {
    let name = skill_dir.file_name().ok_or("bad skill folder")?;
    let target_parent = if enable { root.to_path_buf() } else { disabled_dir_for(root) };
    let target = target_parent.join(name);
    if target == skill_dir {
        return Ok(target);
    }
    if target.exists() {
        return Err(format!("{} already exists", target.display()));
    }
    std::fs::create_dir_all(&target_parent).map_err(|e| e.to_string())?;
    std::fs::rename(skill_dir, &target).map_err(|e| e.to_string())?;
    Ok(target)
}

/// Safe folder name: letters, digits, `-`, `_`, `.`; not starting with `.`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Turn free text into a skill folder name.
pub fn slug(name: &str) -> String {
    let mut s: String = name
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    s.trim_matches('-').chars().take(64).collect()
}

/// SKILL.md template for "New skill".
pub fn template(name: &str) -> String {
    format!(
        "---\r\nname: {name}\r\ndescription: One line saying when to use this skill. jcode lists this in every turn, so keep it short.\r\n---\r\n\r\n# {name}\r\n\r\n## When to use\r\n\r\n- Describe the situations this skill is for.\r\n\r\n## Steps\r\n\r\n1. First step.\r\n2. Second step.\r\n"
    )
}

/// Create `<root>/<slug>/SKILL.md` from the template.
pub fn create_skill(root: &Path, name: &str) -> Result<PathBuf, String> {
    let s = slug(name);
    if !valid_name(&s) {
        return Err("use letters, digits and dashes for the skill name".into());
    }
    let dir = root.join(&s);
    if dir.exists() || disabled_dir_for(root).join(&s).exists() {
        return Err(format!("skill {s} already exists"));
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("SKILL.md"), template(&s)).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Recursive copy of plain files and folders. Skips `.git`, symlinks and anything past the
/// limits. Never runs anything.
pub fn copy_tree(src: &Path, dst: &Path) -> Result<(usize, u64), String> {
    let mut files = 0usize;
    let mut bytes = 0u64;
    copy_inner(src, dst, &mut files, &mut bytes)?;
    Ok((files, bytes))
}

fn copy_inner(src: &Path, dst: &Path, files: &mut usize, bytes: &mut u64) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    let rd = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if ft.is_dir() {
            copy_inner(&from, &to, files, bytes)?;
        } else if ft.is_file() {
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            *files += 1;
            *bytes += len;
            if *files > MAX_COPY_FILES || *bytes > MAX_COPY_BYTES {
                return Err("source is too large to install as a skill".into());
            }
            std::fs::copy(&from, &to).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Skill folders inside a source tree: the root itself when it has SKILL.md, else
/// `skills/*/SKILL.md` and `*/SKILL.md` one level down.
pub fn find_skill_dirs(src: &Path) -> Vec<PathBuf> {
    if src.join("SKILL.md").is_file() {
        return vec![src.to_path_buf()];
    }
    let mut out: Vec<PathBuf> =
        subdirs(&src.join("skills")).into_iter().filter(|d| d.join("SKILL.md").is_file()).collect();
    if out.is_empty() {
        out = subdirs(src).into_iter().filter(|d| d.join("SKILL.md").is_file()).collect();
    }
    out
}

/// Install one skill folder into `root` under its frontmatter name (or folder name).
pub fn install_skill_dir(skill_src: &Path, root: &Path) -> Result<String, String> {
    let head = jconfig::read_head(&skill_src.join("SKILL.md"), HEAD_BYTES).ok_or("missing SKILL.md")?;
    let folder = skill_src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = parse_frontmatter(&head).and_then(|(fm, _)| fm.name).map(|n| slug(&n)).unwrap_or_else(|| slug(&folder));
    if !valid_name(&name) {
        return Err(format!("skill name {name:?} is not a safe folder name"));
    }
    let dst = root.join(&name);
    if dst.exists() || disabled_dir_for(root).join(&name).exists() {
        return Err(format!("skill {name} is already installed"));
    }
    if let Err(e) = copy_tree(skill_src, &dst) {
        let _ = std::fs::remove_dir_all(&dst);
        return Err(e);
    }
    Ok(name)
}

/// Accept only remote git URLs (https / ssh / git@) that cannot be parsed as options.
pub fn valid_git_url(url: &str) -> bool {
    let u = url.trim();
    !u.is_empty()
        && !u.starts_with('-')
        && !u.chars().any(|c| c.is_whitespace() || c.is_control())
        && (u.starts_with("https://") || u.starts_with("ssh://") || u.starts_with("git@"))
}

/// Fresh staging folder under `~/.jcode/cache/jcode-plus-staging`.
pub fn staging_dir() -> Result<PathBuf, String> {
    let base = jconfig::jcode_home().ok_or("no jcode home")?.join("cache").join("jcode-plus-staging");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = base.join(format!("s{stamp:x}"));
    std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Shallow clone (no submodules, no hooks, no prompts) into a staging folder. Background only.
pub fn git_clone(url: &str) -> Result<PathBuf, String> {
    if !valid_git_url(url) {
        return Err("use an https://, ssh:// or git@ URL".into());
    }
    let dir = staging_dir()?;
    let dir_s = dir.to_string_lossy().into_owned();
    let args = [
        "-c",
        "core.hooksPath=NUL",
        "-c",
        "protocol.file.allow=never",
        "clone",
        "--depth",
        "1",
        "--no-recurse-submodules",
        "--",
        url.trim(),
        dir_s.as_str(),
    ];
    match jconfig::run_quiet("git", &args, None, std::time::Duration::from_secs(120)) {
        Ok((true, _)) => Ok(dir),
        Ok((false, out)) => {
            let _ = std::fs::remove_dir_all(&dir);
            Err(format!("git clone failed: {}", out.lines().last().unwrap_or("").trim()))
        },
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            Err(e)
        },
    }
}

/// Remove a staging folder we created (only inside the staging base).
pub fn cleanup_staging(dir: &Path) {
    if dir.components().any(|c| c.as_os_str() == "jcode-plus-staging") {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_yaml_crlf_and_fallback() {
        let (fm, body) = parse_frontmatter("---\r\nname: my-skill\r\ndescription: Does things.\r\n---\r\n# Body\r\n").unwrap();
        assert_eq!(fm.name.as_deref(), Some("my-skill"));
        assert_eq!(fm.description.as_deref(), Some("Does things."));
        assert_eq!(body, "# Body\r\n");

        let (fm, _) = parse_frontmatter("\u{feff}---\ndescription: >\n  folded\n  text\nname: x\n---\n").unwrap();
        assert_eq!(fm.description.as_deref(), Some("folded text"));
        assert_eq!(fm.name.as_deref(), Some("x"));

        // Invalid YAML (unquoted colon) falls back to key: value lines.
        let (fm, _) = parse_frontmatter("---\nname: odd\ndescription: use when: always\n  - [\n---\n").unwrap();
        assert_eq!(fm.name.as_deref(), Some("odd"));
        assert_eq!(fm.description.as_deref(), Some("use when: always"));

        assert!(parse_frontmatter("# no frontmatter").is_none());
        assert!(parse_frontmatter("---\nname: unterminated\n").is_none());
    }

    #[test]
    fn scan_toggle_create_and_install() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");
        let made = create_skill(&root, "My Skill").unwrap();
        assert_eq!(made.file_name().unwrap(), "my-skill");
        assert!(create_skill(&root, "my skill").is_err());

        let roots = vec![SkillRoot { scope: Scope::Global, dir: root.clone() }];
        let skills = scan(&roots);
        assert_eq!(skills.len(), 1);
        let s = &skills[0];
        assert!(s.enabled && s.has_frontmatter);
        assert_eq!(s.name, "my-skill");
        let expect = estimate_tokens(s.name.chars().count() + s.description.chars().count());
        assert_eq!(s.listing_tokens, expect);

        let moved = set_enabled(&s.dir, &root, false).unwrap();
        assert_eq!(moved, tmp.path().join("skills-disabled").join("my-skill"));
        let skills = scan(&roots);
        assert!(!skills[0].enabled);
        set_enabled(&skills[0].dir, &root, true).unwrap();
        assert!(scan(&roots)[0].enabled);

        // Install from a source tree with skills/* and a .git folder that must not be copied.
        let src = tmp.path().join("src");
        std::fs::create_dir_all(src.join("skills").join("a").join("ref")).unwrap();
        std::fs::create_dir_all(src.join("skills").join("a").join(".git")).unwrap();
        std::fs::write(src.join("skills").join("a").join("SKILL.md"), "---\nname: Alpha Tool\ndescription: d\n---\n").unwrap();
        std::fs::write(src.join("skills").join("a").join("ref").join("x.md"), "x").unwrap();
        let dirs = find_skill_dirs(&src);
        assert_eq!(dirs.len(), 1);
        let name = install_skill_dir(&dirs[0], &root).unwrap();
        assert_eq!(name, "alpha-tool");
        assert!(root.join("alpha-tool").join("ref").join("x.md").is_file());
        assert!(!root.join("alpha-tool").join(".git").exists());
        assert!(install_skill_dir(&dirs[0], &root).is_err());
    }

    #[test]
    fn names_and_urls() {
        assert_eq!(slug("  Hello, World! "), "hello-world");
        assert!(valid_name("a-b_c.1"));
        assert!(!valid_name("../x"));
        assert!(!valid_name(".hidden"));
        assert!(valid_git_url("https://github.com/a/b.git"));
        assert!(valid_git_url("git@github.com:a/b.git"));
        assert!(!valid_git_url("--upload-pack=evil"));
        assert!(!valid_git_url("file:///etc"));
        assert!(!valid_git_url("https://x y"));
        assert_eq!(disabled_dir_for(Path::new("/h/.jcode/skills")), PathBuf::from("/h/.jcode/skills-disabled"));
    }
}

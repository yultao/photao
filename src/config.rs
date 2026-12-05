use std::env;
use std::path::{Component, Path, PathBuf};

/// Runtime settings from env + CLI. Prefer these over hardcoded paths.
#[derive(Clone, Debug)]
pub struct Config {
    pub api_base: String,
    /// First root is the library label in the UI; all roots form the read allowlist.
    pub roots: Vec<PathBuf>,
    pub model: Option<String>,
    pub offline: bool,
}

impl Config {
    pub fn default_api() -> &'static str {
        "http://127.0.0.1:9090/v1"
    }

    pub fn from_env_and_args() -> Result<Self, String> {
        let mut api_base = env::var("PHOTAO_API").unwrap_or_else(|_| Self::default_api().into());
        let mut roots: Vec<PathBuf> = Vec::new();
        let mut model = env::var("PHOTAO_MODEL").ok().filter(|m| !m.trim().is_empty());
        let mut offline = false;

        if let Ok(root) = env::var("PHOTAO_ROOT") {
            for part in split_roots(&root) {
                push_root(&mut roots, part);
            }
        }
        if let Ok(allow) = env::var("PHOTAO_ALLOW") {
            for part in split_roots(&allow) {
                push_root(&mut roots, part);
            }
        }

        let mut args = env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                "--offline" => offline = true,
                "--api" => {
                    api_base = args
                        .next()
                        .ok_or_else(|| "missing value for --api".to_string())?;
                }
                "--root" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "missing value for --root".to_string())?;
                    push_root(&mut roots, value);
                }
                "--allow" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "missing value for --allow".to_string())?;
                    push_root(&mut roots, value);
                }
                "--model" => {
                    model = Some(
                        args.next()
                            .ok_or_else(|| "missing value for --model".to_string())?,
                    );
                }
                other if other.starts_with('-') => {
                    return Err(format!("unknown flag: {other}"));
                }
                other => {
                    return Err(format!("unexpected argument: {other}"));
                }
            }
        }

        api_base = api_base.trim_end_matches('/').to_string();
        Ok(Self {
            api_base,
            roots,
            model,
            offline,
        })
    }

    pub fn display_root(&self) -> String {
        self.roots
            .first()
            .map(|root| root.display().to_string())
            .unwrap_or_else(|| "(set --root /path/to/photos)".to_string())
    }

    /// Keep only paths that resolve under a configured root.
    /// Returns the original strings so UI/notes still match the agent reply.
    pub fn filter_allowed_paths(&self, paths: Vec<String>) -> Vec<String> {
        paths
            .into_iter()
            .filter(|path| self.allow_path(path).is_some())
            .collect()
    }

    /// Resolve `path` if it lies under any configured root.
    pub fn allow_path(&self, path: &str) -> Option<PathBuf> {
        if self.roots.is_empty() {
            return None;
        }
        let candidate = resolve_path(Path::new(path))?;
        for root in &self.roots {
            let Ok(root) = root.canonicalize() else {
                // Root may not exist yet; still compare lexically after normalization.
                let root = normalize_path(root);
                if path_under(&candidate, &root) {
                    return Some(candidate);
                }
                continue;
            };
            if path_under(&candidate, &root) {
                return Some(candidate);
            }
        }
        None
    }
}

fn print_help() {
    println!(
        "\
photao — natural-language local photo find

Usage:
  photao [options]

Options:
  --api URL       OpenAI-compatible base (default: {api}, or PHOTAO_API)
  --root DIR      Photo library root (required to preview/open; PHOTAO_ROOT)
  --allow DIR     Extra readable root (repeatable; PHOTAO_ALLOW, colon-separated)
  --model ID      Preferred model id (PHOTAO_MODEL)
  --offline       Do not call the API (UI-only)
  -h, --help      Show this help

Daily loop:
  1. Start your local agent API on :9090 (or pass --api).
  2. photao --root ~/Pictures
  3. Ask in natural language; confirm a candidate; Enter / Ctrl+O opens it externally.
",
        api = Config::default_api()
    );
}

fn split_roots(value: &str) -> Vec<String> {
    value
        .split([':', '\n'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

fn push_root(roots: &mut Vec<PathBuf>, value: impl AsRef<str>) {
    let path = PathBuf::from(value.as_ref().trim());
    if path.as_os_str().is_empty() {
        return;
    }
    if !roots.iter().any(|existing| existing == &path) {
        roots.push(path);
    }
}

/// Normalize `.` / `..` without requiring the full path to exist.
fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn resolve_path(path: &Path) -> Option<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir().ok()?.join(path)
    };
    if let Ok(canon) = absolute.canonicalize() {
        return Some(canon);
    }

    // Missing file: canonicalize the longest existing ancestor, then append the rest.
    let mut ancestor = absolute.clone();
    let mut missing = Vec::new();
    while !ancestor.exists() {
        match ancestor.file_name() {
            Some(name) => {
                missing.push(name.to_os_string());
                ancestor.pop();
            }
            None => break,
        }
    }
    if ancestor.exists() {
        let mut base = ancestor.canonicalize().ok()?;
        for part in missing.into_iter().rev() {
            base.push(part);
        }
        Some(normalize_path(&base))
    } else {
        Some(normalize_path(&absolute))
    }
}

fn path_under(path: &Path, root: &Path) -> bool {
    let path = normalize_path(path);
    let root = normalize_path(root);
    path.starts_with(&root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn allowlist_accepts_paths_under_root_and_rejects_escape() {
        let dir = std::env::temp_dir().join("photao-allow-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ok")).unwrap();
        fs::write(dir.join("ok/a.png"), b"x").unwrap();
        fs::create_dir_all(dir.join("other")).unwrap();
        fs::write(dir.join("other/b.png"), b"x").unwrap();

        let config = Config {
            api_base: Config::default_api().into(),
            roots: vec![dir.join("ok")],
            model: None,
            offline: true,
        };

        let allowed = config
            .allow_path(dir.join("ok/a.png").to_str().unwrap())
            .unwrap();
        assert!(allowed.ends_with("a.png"));

        assert!(
            config
                .allow_path(dir.join("other/b.png").to_str().unwrap())
                .is_none()
        );
        assert!(
            config
                .allow_path(dir.join("ok/../other/b.png").to_str().unwrap())
                .is_none()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_roots_block_all_reads() {
        let config = Config {
            api_base: Config::default_api().into(),
            roots: vec![],
            model: None,
            offline: true,
        };
        assert!(config.allow_path("/tmp/x.png").is_none());
    }
}

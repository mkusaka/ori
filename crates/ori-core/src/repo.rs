use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::hash::HashKind;
use crate::object::{GitObject, read_loose, write_loose};
use crate::pack;

pub struct Repository {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub worktree: Option<PathBuf>,
    pub hash: HashKind,
}

impl Repository {
    pub fn discover() -> Result<Self> {
        let cwd = env::current_dir().map_err(|e| e.to_string())?;
        if let Some(git_dir) = env::var_os("GIT_DIR") {
            let git_dir = absolute_path(&cwd, Path::new(&git_dir));
            let worktree =
                env::var_os("GIT_WORK_TREE").map(|value| absolute_path(&cwd, Path::new(&value)));
            return Self::open(git_dir, worktree);
        }
        for path in cwd.ancestors() {
            let dot_git = path.join(".git");
            if dot_git.is_dir() {
                return Self::open(dot_git, Some(path.to_path_buf()));
            }
            if dot_git.is_file() {
                let entry = fs::read_to_string(&dot_git).map_err(|e| e.to_string())?;
                let target = entry
                    .strip_prefix("gitdir:")
                    .ok_or("invalid .git gitdir file")?
                    .trim();
                let git_dir = absolute_path(path, Path::new(target));
                return Self::open(git_dir, Some(path.to_path_buf()));
            }
            if path.join("HEAD").is_file() && path.join("objects").is_dir() {
                return Self::open(path.to_path_buf(), None);
            }
        }
        Err("not a git repository (or any of the parent directories): .git".into())
    }

    pub fn open(git_dir: PathBuf, worktree: Option<PathBuf>) -> Result<Self> {
        if !git_dir.join("HEAD").is_file() {
            return Err(format!("invalid git directory: {}", git_dir.display()).into());
        }
        let commondir_path = git_dir.join("commondir");
        let common_dir = if commondir_path.is_file() {
            let contents = fs::read_to_string(&commondir_path).map_err(|e| e.to_string())?;
            absolute_path(&git_dir, Path::new(contents.trim()))
        } else {
            git_dir.clone()
        };
        let config = fs::read_to_string(common_dir.join("config")).unwrap_or_default();
        let hash = match get_git_config(&config, "extensions", "objectformat").as_deref() {
            Some("sha256") => HashKind::Sha256,
            None | Some("sha1") => HashKind::Sha1,
            Some(other) => {
                return Err(format!("unsupported repository object format: {other}").into());
            }
        };
        if let Some(v) = get_git_config(&config, "extensions", "refstorage")
            && v != "files"
        {
            return Err(format!("unsupported reference backend: {v}").into());
        }
        let version = get_git_config(&config, "core", "repositoryformatversion")
            .unwrap_or_else(|| "0".to_string());
        if version != "0" && version != "1" {
            return Err(format!("unsupported repository format version: {version}").into());
        }
        // Reading an unknown extension as if it were understood can corrupt a repo.
        if version == "1" {
            reject_unknown_extensions(&config)?;
        }
        Ok(Self {
            git_dir,
            common_dir,
            worktree,
            hash,
        })
    }

    pub fn objects_dir(&self) -> PathBuf {
        env::var_os("GIT_OBJECT_DIRECTORY")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.common_dir.join("objects"))
    }

    pub fn read_object(&self, oid: &[u8]) -> Result<GitObject> {
        self.read_object_depth(oid, 0)
    }

    pub(crate) fn read_object_depth(&self, oid: &[u8], depth: usize) -> Result<GitObject> {
        if oid.len() != self.hash.size() {
            return Err("object id length mismatch".into());
        }
        if depth > 128 {
            return Err("delta chain depth limit exceeded".into());
        }
        let oid_text = crate::hash::hex_encode(oid);
        let path = self.objects_dir().join(&oid_text[..2]).join(&oid_text[2..]);
        if path.exists() {
            return read_loose(&path, oid, self.hash);
        }
        if let Some(obj) = pack::find_packed(self, oid, depth)? {
            return Ok(obj);
        }
        Err(format!("bad object {}", oid_text).into())
    }

    pub fn write_object(&self, object: &GitObject) -> Result<Vec<u8>> {
        write_loose(&self.objects_dir(), object, self.hash)
    }
}

pub fn absolute_path(base: &Path, target: &Path) -> PathBuf {
    if target.is_absolute() {
        target.to_path_buf()
    } else {
        base.join(target)
    }
}

fn get_git_config(contents: &str, section: &str, key: &str) -> Option<String> {
    let mut active = false;
    let mut result = None;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            let head = &line[1..line.len() - 1];
            active = head.trim().eq_ignore_ascii_case(section);
            continue;
        }
        if !active || line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            result = Some(v.trim().trim_matches('"').to_ascii_lowercase());
        }
    }
    result
}

fn reject_unknown_extensions(config: &str) -> Result<()> {
    let mut section = String::new();
    for raw in config.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
        } else if section == "extensions"
            && !line.is_empty()
            && !line.starts_with('#')
            && !line.starts_with(';')
        {
            let key = line
                .split('=')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            // Extensions advertised here are recognized by the reader; this is NOT a
            // claim that all combinations are writable or fully supported.
            if !matches!(key.as_str(), "objectformat" | "refstorage" | "noop") {
                return Err(format!("unsupported Git repository extension: {key}").into());
            }
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct InitOptions {
    pub quiet: bool,
    pub bare: bool,
    pub branch: Option<String>,
    pub object_format: Option<HashKind>,
}

pub fn init_at(path: &Path, opt: &InitOptions) -> Result<PathBuf> {
    let git_dir = if opt.bare {
        path.to_path_buf()
    } else {
        path.join(".git")
    };
    fs::create_dir_all(&git_dir).map_err(|e| e.to_string())?;
    for dir in [
        "objects",
        "objects/info",
        "objects/pack",
        "refs",
        "refs/heads",
        "refs/tags",
        "hooks",
        "info",
    ] {
        fs::create_dir_all(git_dir.join(dir)).map_err(|e| e.to_string())?;
    }
    let head_path = git_dir.join("HEAD");
    if !head_path.exists() {
        let branch = opt.branch.as_deref().unwrap_or("master");
        if branch.is_empty()
            || branch.starts_with('.')
            || branch.chars().any(|ch| " ~^:?*[\\".contains(ch))
            || branch.contains("..")
            || branch.ends_with(".lock")
            || branch.ends_with('/')
        {
            return Err("invalid initial branch name".into());
        }
        fs::write(&head_path, format!("ref: refs/heads/{branch}\n")).map_err(|e| e.to_string())?;
    }
    let config_path = git_dir.join("config");
    if !config_path.exists() {
        let sha256 = opt.object_format == Some(HashKind::Sha256);
        let version = if sha256 { 1 } else { 0 };
        let mut contents = format!(
            "[core]\n\trepositoryformatversion = {version}\n\tfilemode = true\n\tbare = {}\n",
            opt.bare
        );
        if !opt.bare {
            contents.push_str("\tlogallrefupdates = true\n");
        }
        if sha256 {
            contents.push_str("[extensions]\n\tobjectFormat = sha256\n");
        }
        fs::write(config_path, contents).map_err(|e| e.to_string())?;
    }
    let desc_path = git_dir.join("description");
    if !desc_path.exists() {
        fs::write(
            desc_path,
            b"Unnamed repository; edit this file 'description' to name the repository.\n",
        )
        .map_err(|e| e.to_string())?;
    }
    let exclude = git_dir.join("info/exclude");
    if !exclude.exists() {
        fs::write(
            exclude,
            b"# git ls-files --others --exclude-from=.git/info/exclude\n",
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(git_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_last_wins() {
        let c = "[core]\n bare = false\n[core]\n bare = true\n";
        assert_eq!(get_git_config(c, "core", "bare").as_deref(), Some("true"));
    }
}

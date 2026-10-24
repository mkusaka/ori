use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::Result;
use crate::hash::hex_decode;
use crate::repo::Repository;

impl Repository {
    pub fn resolve_ref(&self, name: &str) -> Result<Vec<u8>> {
        self.resolve_ref_with_depth(name, 0)
    }

    fn resolve_ref_with_depth(&self, name: &str, depth: usize) -> Result<Vec<u8>> {
        if depth > 16 {
            return Err("symbolic ref cycle".into());
        }
        if name.len() == self.hash.size() * 2 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
            return hex_decode(name);
        }
        if name == "HEAD" {
            return self.read_ref_file(&self.git_dir.join("HEAD"), depth);
        }
        let names = if name.starts_with("refs/") {
            vec![name.to_string()]
        } else {
            vec![
                format!("refs/heads/{name}"),
                format!("refs/tags/{name}"),
                format!("refs/remotes/{name}"),
                name.to_string(),
            ]
        };
        for candidate in names {
            if !valid_ref_path(&candidate) {
                continue;
            }
            let path = self.common_dir.join(&candidate);
            if path.is_file() {
                return self.read_ref_file(&path, depth);
            }
            if let Some(value) = self.read_packed_ref(&candidate)? {
                return hex_decode(&value);
            }
        }
        Err(format!(
            "unknown revision or path not in the working tree: '{name}'"
        ))
    }

    fn read_ref_file(&self, path: &Path, depth: usize) -> Result<Vec<u8>> {
        let data = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let trimmed = data.trim();
        if let Some(target) = trimmed.strip_prefix("ref: ") {
            self.resolve_ref_with_depth(target, depth + 1)
        } else {
            let oid = hex_decode(trimmed)?;
            if oid.len() != self.hash.size() {
                return Err("invalid ref object id length".into());
            }
            Ok(oid)
        }
    }

    fn read_packed_ref(&self, name: &str) -> Result<Option<String>> {
        let packed = self.common_dir.join("packed-refs");
        if !packed.exists() {
            return Ok(None);
        }
        for line in fs::read_to_string(packed)
            .map_err(|e| e.to_string())?
            .lines()
        {
            if line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            if let Some((oid, key)) = line.split_once(' ')
                && key.trim() == name
            {
                return Ok(Some(oid.to_owned()));
            }
        }
        Ok(None)
    }

    pub fn enumerate_refs(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut refs = BTreeMap::<String, Vec<u8>>::new();
        let packed = self.common_dir.join("packed-refs");
        if packed.exists() {
            for line in fs::read_to_string(packed)
                .map_err(|e| e.to_string())?
                .lines()
            {
                if line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                if let Some((oid, key)) = line.split_once(' ')
                    && valid_ref_path(key.trim())
                {
                    let bytes = hex_decode(oid)?;
                    if bytes.len() == self.hash.size() {
                        refs.insert(key.trim().to_owned(), bytes);
                    }
                }
            }
        }
        self.walk_ref_tree(&self.common_dir.join("refs"), "refs", &mut refs)?;
        Ok(refs)
    }

    fn walk_ref_tree(
        &self,
        folder: &Path,
        prefix: &str,
        output: &mut BTreeMap<String, Vec<u8>>,
    ) -> Result<()> {
        if !folder.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(folder).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry
                .file_name()
                .to_str()
                .ok_or("non-UTF-8 ref name not supported")?
                .to_string();
            if name.ends_with(".lock") {
                continue;
            }
            let key = format!("{prefix}/{name}");
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                self.walk_ref_tree(&entry.path(), &key, output)?;
            } else if kind.is_file() && valid_ref_path(&key) {
                output.insert(key, self.read_ref_file(&entry.path(), 0)?);
            }
        }
        Ok(())
    }
}

fn valid_ref_path(name: &str) -> bool {
    name.starts_with("refs/")
        && !name.contains("..")
        && !name.contains("@{")
        && !name.chars().any(|ch| "\\:*?[^~ ".contains(ch))
        && !name
            .split('/')
            .any(|p| p.is_empty() || p == "." || p.ends_with(".lock"))
}

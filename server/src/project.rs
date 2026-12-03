//! Fixture files (<data>/fixtures/*.toml) and projects (<data>/projects/*.toml), read at startup.
//! A project patches fixtures to DMX addresses; everything is checked before the server starts.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use discopult_protocol::{Fixture, UNIVERSE};
use serde::Deserialize;

/// One fixture model, e.g. fixtures/marslite-led-8ch.toml.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureDef {
    name: String,
    channels: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    #[serde(default)]
    patch: Vec<PatchEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchEntry {
    name: String,
    /// File name in fixtures/ without .toml.
    fixture: String,
    address: u16,
}

/// `*.toml` files in `dir` as (name without .toml, path), sorted by name.
fn toml_files(dir: &Path) -> anyhow::Result<Vec<(String, PathBuf)>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "toml")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            files.push((stem.to_owned(), path));
        }
    }
    files.sort();
    Ok(files)
}

fn parse<T: serde::de::DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    toml::from_str(&text).with_context(|| path.display().to_string())
}

/// Load the named project from `data`, or the only one if `name` is None.
/// Returns the project name and its fixtures sorted by address.
pub fn load(data: &Path, name: Option<&str>) -> anyhow::Result<(String, Vec<Fixture>)> {
    let projects = toml_files(&data.join("projects"))?;
    let names: Vec<&str> = projects.iter().map(|(n, _)| n.as_str()).collect();
    let (name, path) = match (name, projects.as_slice()) {
        (Some(n), _) => projects
            .iter()
            .find(|(p, _)| p == n)
            .with_context(|| format!("unknown project '{n}', available: {}", names.join(", ")))?,
        (None, [only]) => only,
        (None, _) => bail!("set DISCOPULT_PROJECT to one of: {}", names.join(", ")),
    };
    let project: Project = parse(path)?;

    let mut defs = HashMap::new();
    for (id, path) in toml_files(&data.join("fixtures"))? {
        defs.insert(id, parse::<FixtureDef>(&path)?);
    }

    let fixtures = resolve(&defs, project).with_context(|| path.display().to_string())?;
    Ok((name.clone(), fixtures))
}

/// Turn patch entries into fixtures and check they fit in the universe without overlapping.
fn resolve(defs: &HashMap<String, FixtureDef>, project: Project) -> anyhow::Result<Vec<Fixture>> {
    let mut names = HashSet::new();
    let mut fixtures = Vec::new();
    for entry in project.patch {
        let what = format!("patch '{}'", entry.name);
        if !names.insert(entry.name.clone()) {
            bail!("{what}: name used twice");
        }
        let Some(def) = defs.get(&entry.fixture) else {
            bail!("{what}: unknown fixture '{}' (no fixtures/{}.toml)", entry.fixture, entry.fixture);
        };
        if def.channels.is_empty() {
            bail!("{what}: fixture '{}' has no channels", entry.fixture);
        }
        let last = usize::from(entry.address) + def.channels.len() - 1;
        if entry.address == 0 || last > UNIVERSE {
            bail!("{what}: needs channels {}-{last}, must be within 1-{UNIVERSE}", entry.address);
        }
        fixtures.push(Fixture {
            name: entry.name,
            model: def.name.clone(),
            address: entry.address,
            channels: def.channels.clone(),
        });
    }

    fixtures.sort_by_key(|f| f.address);
    for pair in fixtures.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let a_last = usize::from(a.address) + a.channels.len() - 1;
        if usize::from(b.address) <= a_last {
            bail!("patch '{}' (from {}) overlaps '{}' ({}-{a_last})", b.name, b.address, a.name, a.address);
        }
    }
    Ok(fixtures)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defs() -> HashMap<String, FixtureDef> {
        let def = |n: usize| FixtureDef { name: format!("{n}ch"), channels: vec!["x".into(); n] };
        HashMap::from([("four".into(), def(4)), ("empty".into(), def(0))])
    }

    fn project(entries: &[(&str, &str, u16)]) -> Project {
        Project {
            patch: entries
                .iter()
                .map(|&(name, fixture, address)| PatchEntry { name: name.into(), fixture: fixture.into(), address })
                .collect(),
        }
    }

    fn err(entries: &[(&str, &str, u16)]) -> String {
        format!("{:#}", resolve(&defs(), project(entries)).unwrap_err())
    }

    #[test]
    fn resolves_sorted_by_address() {
        let fixtures = resolve(&defs(), project(&[("b", "four", 5), ("a", "four", 1), ("end", "four", 509)])).unwrap();
        let order: Vec<_> = fixtures.iter().map(|f| (f.name.as_str(), f.address)).collect();
        assert_eq!(order, [("a", 1), ("b", 5), ("end", 509)]);
        assert_eq!(fixtures[0].model, "4ch");
    }

    #[test]
    fn rejects_bad_patches() {
        assert!(err(&[("a", "four", 1), ("b", "four", 4)]).contains("overlaps"));
        assert!(err(&[("a", "four", 510)]).contains("within 1-512"));
        assert!(err(&[("a", "four", 0)]).contains("within 1-512"));
        assert!(err(&[("a", "nope", 1)]).contains("unknown fixture"));
        assert!(err(&[("a", "empty", 1)]).contains("no channels"));
        assert!(err(&[("a", "four", 1), ("a", "four", 9)]).contains("twice"));
    }

    #[test]
    fn repo_projects_load() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        for (name, _) in toml_files(&data.join("projects")).unwrap() {
            load(&data, Some(&name)).unwrap();
        }
    }
}

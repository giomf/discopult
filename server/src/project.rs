//! Fixture files (<data>/fixtures/*.toml) and projects (<data>/projects/*.toml), read at startup and on import.
//! A project patches fixtures to DMX addresses and holds the functions; the patch is checked before
//! it is used, functions are written back by the server (the patch isn't touched).

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use discopult_protocol::{Channel, ChannelKind, Fixture, Function, Panel, UNIVERSE, Widget};
use serde::{Deserialize, Serialize};

use crate::live::Live;

/// One fixture model, e.g. fixtures/marslite-led-8ch.toml.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureDef {
    name: String,
    /// `[[channel]]` entries in DMX order.
    #[serde(rename = "channel", default)]
    channels: Vec<Channel>,
}

/// A fixture file must describe channels the desk can use: at least one, unique names (scenes refer to them),
/// and a colour as "#rrggbb".
fn check_fixture(def: &FixtureDef) -> anyhow::Result<()> {
    if def.channels.is_empty() {
        bail!("no channels");
    }
    let mut seen = HashSet::new();
    for c in &def.channels {
        let what = format!("channel '{}'", c.name);
        if !seen.insert(&c.name) {
            bail!("{what} twice");
        }
        if let ChannelKind::Color { color } = &c.kind
            && !(color.len() == 7 && color.starts_with('#') && color[1..].chars().all(|h| h.is_ascii_hexdigit()))
        {
            bail!("{what}: color must look like \"#ff0000\", not \"{color}\"");
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    /// Shown in the UI. Without one it goes by its file's name.
    #[serde(default)]
    name: String,
    #[serde(default)]
    patch: Vec<PatchEntry>,
    #[serde(default)]
    function: Vec<Function>,
    show: ShowSettings,
    /// The Show panel's widgets, each at its place on the grid.
    #[serde(default)]
    widget: Vec<Widget>,
}

/// `[show]`: the Show panel's grid.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShowSettings {
    columns: u16,
    rows: u16,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchEntry {
    name: String,
    /// File name in fixtures/ without .toml.
    fixture: String,
    address: u16,
}

pub struct Loaded {
    pub path: PathBuf,
    pub live: Live,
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
pub fn load(data: &Path, name: Option<&str>) -> anyhow::Result<Loaded> {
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
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let live = from_text(data, &text, name).with_context(|| path.display().to_string())?;
    Ok(Loaded { path: path.clone(), live })
}

/// Check a project file's text against the fixtures in `data` and make it ready to run. `file_name` (without .toml) is
/// its name if the text has none.
pub fn from_text(data: &Path, text: &str, file_name: &str) -> anyhow::Result<Live> {
    let project: Project = toml::from_str(text)?;

    let mut defs = HashMap::new();
    for (id, path) in toml_files(&data.join("fixtures"))? {
        let def: FixtureDef = parse(&path)?;
        check_fixture(&def).with_context(|| path.display().to_string())?;
        defs.insert(id, def);
    }

    let functions = project.function;
    let fixtures = resolve_patch(&defs, project.patch)?;
    check_functions(&functions, &fixtures)?;
    let panel = Panel { columns: project.show.columns, rows: project.show.rows, widgets: project.widget };
    panel.check().map_err(|e| anyhow::anyhow!("show: {e}"))?;
    let mut live = Live::new(fixtures, functions);
    live.panel = panel;
    live.name = if project.name.trim().is_empty() { file_name.to_owned() } else { project.name };
    Ok(live)
}

/// Turn patch entries into fixtures and check they fit in the universe without overlapping.
fn resolve_patch(defs: &HashMap<String, FixtureDef>, patch: Vec<PatchEntry>) -> anyhow::Result<Vec<Fixture>> {
    let mut names = HashSet::new();
    let mut fixtures = Vec::new();
    for entry in patch {
        let what = format!("patch '{}'", entry.name);
        if !names.insert(entry.name.clone()) {
            bail!("{what}: name used twice");
        }
        let Some(def) = defs.get(&entry.fixture) else {
            bail!("{what}: unknown fixture '{}' (no fixtures/{}.toml)", entry.fixture, entry.fixture);
        };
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

/// Unique non-empty names are required (across all functions, they are referenced by name);
/// scene entries the patch doesn't have only warn, they stay in the file and work again once
/// the patch has them.
fn check_functions(functions: &[Function], fixtures: &[Fixture]) -> anyhow::Result<()> {
    let mut names = HashSet::new();
    for function in functions {
        let name = function.name();
        if name.trim().is_empty() {
            bail!("function without a name");
        }
        if !names.insert(name) {
            bail!("function '{name}': name used twice");
        }
        match function {
            Function::Scene { values, .. } => {
                let (_, missing) = crate::live::resolve(values, fixtures);
                if !missing.is_empty() {
                    log::warn!("scene '{name}': not in the patch, skipped: {}", missing.join(", "));
                }
            }
            Function::Chaser { steps, speed, .. } => {
                discopult_protocol::check_steps(steps)
                    .and(discopult_protocol::check_speed(*speed))
                    .map_err(|e| anyhow::anyhow!("chaser '{name}': {e}"))?;
                let is_scene = |n: &str| functions.iter().any(|f| matches!(f, Function::Scene { name, .. } if name == n));
                let missing: Vec<&str> = steps.iter().map(|s| s.scene.as_str()).filter(|n| !is_scene(n)).collect();
                if !missing.is_empty() {
                    log::warn!("chaser '{name}': no such scenes, steps skipped: {}", missing.join(", "));
                }
            }
            Function::Pattern { pattern, .. } => {
                discopult_protocol::check_pattern(pattern).map_err(|e| anyhow::anyhow!("pattern '{name}': {e}"))?;
                let missing: Vec<&str> =
                    pattern.fixtures.iter().map(String::as_str).filter(|n| !fixtures.iter().any(|f| f.name == *n)).collect();
                if !missing.is_empty() {
                    log::warn!("pattern '{name}': not in the patch, skipped: {}", missing.join(", "));
                }
            }
        }
    }
    Ok(())
}

/// Replace the name, the `[[function]]` and `[[widget]]` entries and `[show]` of the project file, keeping everything else as
/// written.
/// Scene values are written in patch order, one inline table per fixture.
pub fn save(path: &Path, name: &str, functions: &[Function], panel: &Panel, fixtures: &[Fixture]) -> anyhow::Result<()> {
    use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut doc: DocumentMut = text.parse().with_context(|| path.display().to_string())?;

    // only when it changed, so a comment behind it stays
    if doc.get("name").and_then(Item::as_str) != Some(name) {
        doc.insert("name", value(name));
    }

    let mut list = ArrayOfTables::new();
    for function in functions {
        let mut table = Table::new();
        table.insert("type", value(serde_type(function)));
        table.insert("name", value(function.name()));
        match function {
            Function::Scene { values: scene, .. } => table.insert("values", Item::Table(scene_table(scene, fixtures))),
            Function::Chaser { steps, speed, .. } => {
                table.insert("speed", value(*speed));
                // [[function.steps]] blocks; times rounded to ms so the file doesn't show float noise
                let mut list = ArrayOfTables::new();
                for s in steps {
                    let ms = |t: f64| (t * 1000.0).round() / 1000.0;
                    let mut step = Table::new();
                    step.insert("scene", value(&s.scene));
                    step.insert("fade_in", value(ms(s.fade_in)));
                    step.insert("hold", value(ms(s.hold)));
                    step.insert("fade_out", value(ms(s.fade_out)));
                    list.push(step);
                }
                table.insert("steps", Item::ArrayOfTables(list))
            }
            Function::Pattern { pattern, .. } => table.insert("pattern", Item::Table(pattern_table(pattern))),
        };
        list.push(table);
    }
    if functions.is_empty() {
        doc.remove("function");
    } else {
        doc.insert("function", Item::ArrayOfTables(list));
    }
    // widgets go last, as serde writes them, so reading and writing can't drift apart; appended as text because
    // tables moved over from another document keep their old positions and would land between the patch entries
    doc.remove("widget");
    // [show] stays where it is in the file; a new one goes at the end, before the widgets
    let show = doc.entry("show").or_insert(Item::Table(Table::new()));
    show["columns"] = value(i64::from(panel.columns));
    show["rows"] = value(i64::from(panel.rows));
    let mut text = doc.to_string();
    if !panel.widgets.is_empty() {
        #[derive(Serialize)]
        struct Widgets<'a> {
            widget: &'a [Widget],
        }
        if !text.ends_with("\n\n") {
            text.push_str(if text.ends_with('\n') { "\n" } else { "\n\n" });
        }
        // each widget's place on one line, `at = { x = 1, y = 0 }`, instead of a [widget.at] block
        let mut widgets: DocumentMut = toml::to_string(&Widgets { widget: &panel.widgets })?.parse()?;
        if let Some(list) = widgets.get_mut("widget").and_then(Item::as_array_of_tables_mut) {
            for widget in list.iter_mut() {
                if let Some(Item::Table(at)) = widget.remove("at") {
                    let mut at = at.into_inline_table();
                    at.fmt();
                    widget.insert("at", value(at));
                }
            }
        }
        text.push_str(&widgets.to_string());
    }
    write(path, &text)
}

/// Replace the file at `path`: temp file, synced, then rename, so a power cut leaves either the old or the new file,
/// never half of one.
pub fn write(path: &Path, text: &str) -> anyhow::Result<()> {
    let tmp = path.with_extension("toml.tmp");
    std::fs::File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

/// The `type` value serde uses for this function, so reading and writing can't drift apart.
fn serde_type(function: &Function) -> String {
    let json = serde_json::to_value(function).expect("Function serializes");
    json["type"].as_str().expect("internally tagged").to_owned()
}

/// `[function.pattern]` with its settings, then `[function.pattern.background]` if it has one and one
/// `[[function.pattern.colors]]` per colour, each with its mix on one line.
fn pattern_table(p: &discopult_protocol::Pattern) -> toml_edit::Table {
    use toml_edit::{Array, ArrayOfTables, InlineTable, Item, Table, value};

    let ms = |t: f64| (t * 1000.0).round() / 1000.0;
    let color_table = |c: &discopult_protocol::PatternColor| {
        let mut color = Table::new();
        let mut mix: InlineTable = c.mix.iter().map(|(k, &v)| (k.as_str(), i64::from(v))).collect();
        mix.fmt();
        color.insert("mix", value(mix));
        color
    };
    let mut table = Table::new();
    table.insert("fixtures", value(p.fixtures.iter().map(String::as_str).collect::<Array>()));
    table.insert("lit", value(i64::from(p.lit)));
    table.insert("fade_in", value(ms(p.fade_in)));
    table.insert("hold", value(ms(p.hold)));
    table.insert("fade_out", value(ms(p.fade_out)));
    table.insert("wait", value(ms(p.wait)));
    let direction = serde_json::to_value(p.direction).expect("Direction serializes");
    table.insert("direction", value(direction.as_str().expect("unit variant")));
    table.insert("speed", value(p.speed));
    if let Some(background) = &p.background {
        table.insert("background", Item::Table(color_table(background)));
    }
    table.insert("colors", Item::ArrayOfTables(p.colors.iter().map(color_table).collect::<ArrayOfTables>()));
    table
}

/// `"LED 1" = { Dimmer = 255, Red = 255 }` lines: fixtures and channels in patch order,
/// then anything the patch no longer has.
fn scene_table(scene: &discopult_protocol::SceneValues, fixtures: &[Fixture]) -> toml_edit::Table {
    use toml_edit::{InlineTable, Table, value};

    let mut order: Vec<&String> = fixtures.iter().map(|f| &f.name).filter(|n| scene.contains_key(*n)).collect();
    order.extend(scene.keys().filter(|n| !fixtures.iter().any(|f| &f.name == *n)));

    let mut values = Table::new();
    for fixture_name in order {
        let channels = &scene[fixture_name];
        let patched: Vec<&str> = fixtures
            .iter()
            .find(|f| &f.name == fixture_name)
            .map_or(Vec::new(), |f| f.channels.iter().map(|c| c.name.as_str()).collect());
        let mut line = InlineTable::new();
        for &name in patched.iter().filter(|c| channels.contains_key(**c)) {
            line.insert(name, i64::from(channels[name]).into());
        }
        for (name, &v) in channels.iter().filter(|(c, _)| !patched.contains(&c.as_str())) {
            line.insert(name.as_str(), i64::from(v).into());
        }
        line.fmt();
        values.insert(fixture_name, value(line));
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defs() -> HashMap<String, FixtureDef> {
        let def = |n: usize| FixtureDef { name: format!("{n}ch"), channels: (0..n).map(|i| generic(&format!("c{i}"))).collect() };
        HashMap::from([("four".into(), def(4))])
    }

    fn generic(name: &str) -> Channel {
        Channel { name: name.into(), kind: ChannelKind::Generic, home: 0 }
    }

    /// The check's error for a fixture file with this text.
    fn fixture_err(text: &str) -> String {
        format!("{:#}", check_fixture(&toml::from_str(text).unwrap()).unwrap_err())
    }

    #[test]
    fn rejects_bad_fixture_files() {
        let ch = |extra: &str| format!("name = \"f\"\n[[channel]]\nname = \"a\"\n{extra}\n");
        assert!(fixture_err("name = \"f\"").contains("no channels"));
        assert!(fixture_err(&format!("{}[[channel]]\nname = \"a\"\ntype = \"strobe\"\n", ch("type = \"strobe\""))).contains("twice"));
        assert!(fixture_err(&ch("type = \"color\"\ncolor = \"red\"")).contains("#ff0000"));
        check_fixture(&toml::from_str(&ch("type = \"strobe\"\nhome = 0")).unwrap()).unwrap(); // and a good one
    }

    fn patch(entries: &[(&str, &str, u16)]) -> Vec<PatchEntry> {
        entries
            .iter()
            .map(|&(name, fixture, address)| PatchEntry { name: name.into(), fixture: fixture.into(), address })
            .collect()
    }

    fn err(entries: &[(&str, &str, u16)]) -> String {
        format!("{:#}", resolve_patch(&defs(), patch(entries)).unwrap_err())
    }

    #[test]
    fn resolves_sorted_by_address() {
        let fixtures = resolve_patch(&defs(), patch(&[("b", "four", 5), ("a", "four", 1), ("end", "four", 509)])).unwrap();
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
        assert!(err(&[("a", "four", 1), ("a", "four", 9)]).contains("twice"));
    }

    #[test]
    fn repo_projects_load() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        for (name, _) in toml_files(&data.join("projects")).unwrap() {
            load(&data, Some(&name)).unwrap();
        }
    }

    #[test]
    fn save_keeps_the_patch_and_round_trips_functions() {
        let dir = std::env::temp_dir().join(format!("discopult-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.toml");
        let patch_text = "# my comment\n[[patch]]\nname = \"LED 1\"\nfixture = \"four\"\naddress = 1\n";
        std::fs::write(&path, patch_text).unwrap();

        let fixtures = resolve_patch(&defs(), patch(&[("LED 1", "four", 1)])).unwrap();
        let mut values = discopult_protocol::SceneValues::new();
        values.entry("LED 1".into()).or_default().extend([("c2".to_string(), 255), ("c0".to_string(), 9)]);
        let scene = Function::Scene { name: "Red wash".into(), values };
        let step = discopult_protocol::Step { scene: "Red wash".into(), fade_in: 0.1, hold: 1.0, fade_out: 0.0 };
        let chaser = Function::Chaser { name: "Chase".into(), steps: vec![step], speed: 2.0 };
        let red = discopult_protocol::PatternColor { mix: [("Red".into(), 255), ("UV".into(), 40)].into() };
        let pattern = discopult_protocol::Pattern {
            fixtures: vec!["LED 1".into()],
            colors: vec![red],
            lit: 1,
            hold: 0.25,
            wait: 3.0,
            fade_in: 0.1,
            fade_out: 0.5,
            direction: discopult_protocol::Direction::Bounce,
            speed: 1.5,
            background: Some(discopult_protocol::PatternColor { mix: [("Blue".into(), 60)].into() }),
        };
        let pattern = Function::Pattern { name: "Run".into(), pattern };
        let functions = [scene, chaser, pattern];
        let at = |x, y| discopult_protocol::Cell { x, y };
        let widgets = vec![
            Widget::Button { at: at(0, 0), label: String::new(), function: "Red wash".into(), flash: true, color: "#ff0000".into() },
            Widget::Fader { at: at(1, 0), label: "Wash".into(), function: "Red wash".into() },
            Widget::Solo {
                at: at(2, 0),
                label: "Looks".into(),
                buttons: vec![discopult_protocol::SoloButton { label: "A".into(), function: "Chase".into(), color: String::new() }],
            },
        ];
        let panel = Panel { columns: 5, rows: 4, widgets };
        save(&path, "Garden \"24\"", &functions, &panel, &fixtures).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("name = ") && text.contains(patch_text), "name missing or patch part changed:\n{text}");
        assert!(text.contains("type = \"scene\"\nname = \"Red wash\""), "unexpected function format:\n{text}");
        assert!(text.contains(r#""LED 1" = { c0 = 9, c2 = 255 }"#), "unexpected scene format:\n{text}");
        let project: Project = parse(&path).unwrap();
        assert!(text.contains("name = \"Chase\"\nspeed = 2.0\n"), "chaser speed missing:\n{text}");
        assert!(text.contains("[[function.steps]]\nscene = \"Red wash\"\nfade_in = 0.1\nhold = 1.0\nfade_out = 0.0"), "unexpected chaser format:\n{text}");
        assert!(
            text.contains("[function.pattern]\nfixtures = [\"LED 1\"]\nlit = 1\nfade_in = 0.1\nhold = 0.25\nfade_out = 0.5\nwait = 3.0\ndirection = \"bounce\"\nspeed = 1.5\n\n[function.pattern.background]\nmix = { Blue = 60 }\n\n[[function.pattern.colors]]\nmix = { Red = 255, UV = 40 }"),
            "unexpected pattern format:\n{text}"
        );
        assert_eq!(project.name, "Garden \"24\"");
        assert_eq!(project.function, functions);
        assert_eq!((project.show.columns, project.show.rows, &project.widget), (5, 4, &panel.widgets));
        assert!(text.contains("[show]\ncolumns = 5\nrows = 4\n"), "show size missing:\n{text}");
        assert!(
            text.contains("[[widget]]\ntype = \"fader\"\nlabel = \"Wash\"\nfunction = \"Red wash\"\nat = { x = 1, y = 0 }\n"),
            "unexpected widget format:\n{text}"
        );
        assert!(text.find("[[function]]") < text.find("[[widget]]"), "widgets must come last:\n{text}");
        save(&path, &project.name, &functions, &panel, &fixtures).unwrap(); // saving what was loaded changes nothing
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

        save(&path, "Empty", &[], &Panel::new(), &fixtures).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim_end(), format!("name = \"Empty\"\n{patch_text}\n[show]\ncolumns = 14\nrows = 7"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

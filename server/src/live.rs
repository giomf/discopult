//! Everything that changes while running: faders, functions and their levels, and the output merge.

use std::collections::HashMap;
use std::time::Instant;

use discopult_protocol::{Fixture, Function, Levels, SceneValues, ServerMsg, Step, UNIVERSE, Widget};

pub struct Live {
    pub fixtures: Vec<Fixture>,
    pub faders: [u8; UNIVERSE],
    pub functions: Vec<Function>,
    pub levels: Levels,
    /// DMX values per scene, same order as `functions` (empty for other types); recomputed when functions change.
    layers: Vec<Vec<(usize, u8)>>,
    /// Faders from before editing started; put back when editing ends.
    before_edit: Option<[u8; UNIVERSE]>,
    /// When each playing function went up from level 0; chasers run from there.
    started: HashMap<String, Instant>,
    /// Grand master, scales the whole output; 255 = full. Live only, like levels.
    pub master: u8,
    /// Output dark while on.
    pub blackout: bool,
    /// The Show panel; saved with the functions.
    pub panel: Vec<Widget>,
}

/// DMX channels (0-based) and values of scene values in the given patch,
/// plus the "fixture" or "fixture/channel" entries the patch doesn't have.
pub fn resolve(values: &SceneValues, fixtures: &[Fixture]) -> (Vec<(usize, u8)>, Vec<String>) {
    let mut out = Vec::new();
    let mut missing = Vec::new();
    for (fixture_name, channels) in values {
        let Some(fixture) = fixtures.iter().find(|f| &f.name == fixture_name) else {
            missing.push(fixture_name.clone());
            continue;
        };
        for (channel, &v) in channels {
            match fixture.channels.iter().position(|c| c == channel) {
                Some(i) => out.push((usize::from(fixture.address) - 1 + i, v)),
                None => missing.push(format!("{fixture_name}/{channel}")),
            }
        }
    }
    (out, missing)
}

/// `v` at `level` (255 = unchanged), rounded.
fn scale(v: u8, level: u8) -> u8 {
    ((u16::from(v) * u16::from(level) + 127) / 255) as u8
}

/// Output = faders, raised by every layer's values scaled by its level (HTP: highest wins).
pub fn merge<'a>(faders: &[u8], layers: impl IntoIterator<Item = (&'a [(usize, u8)], u8)>) -> [u8; UNIVERSE] {
    let mut out = [0; UNIVERSE];
    let n = faders.len().min(UNIVERSE);
    out[..n].copy_from_slice(&faders[..n]);
    for (values, level) in layers {
        if level == 0 {
            continue;
        }
        for &(ch, v) in values {
            if let Some(o) = out.get_mut(ch) {
                *o = (*o).max(scale(v, level));
            }
        }
    }
    out
}

/// How much each step of a chaser shows, 0.0-1.0, `t` seconds after the chaser started; in step order.
/// The chaser loops; a step's fade out runs on into the next steps, also across the loop.
/// shortcut: a fade out longer than the whole loop is cut off after one loop; fine for normal chases
pub fn step_envelopes(steps: &[Step], t: f64) -> Vec<f64> {
    let cycle: f64 = steps.iter().map(|s| s.fade_in + s.hold).sum();
    if cycle <= 0.0 {
        return vec![0.0; steps.len()];
    }
    let pos = t % cycle;
    let mut start = 0.0;
    steps
        .iter()
        .map(|s| {
            // seconds since this step began in the current loop, and in the previous one (still fading out)
            let env = [pos - start, pos - start + cycle]
                .into_iter()
                .filter(|&r| r >= 0.0 && r <= t)
                .map(|r| envelope(s, r))
                .fold(0.0, f64::max);
            start += s.fade_in + s.hold;
            env
        })
        .collect()
}

/// One step `r` seconds after it began: ramp up, hold, ramp down, off.
fn envelope(s: &Step, r: f64) -> f64 {
    if r < s.fade_in {
        r / s.fade_in
    } else if r < s.fade_in + s.hold {
        1.0
    } else if r < s.fade_in + s.hold + s.fade_out {
        1.0 - (r - s.fade_in - s.hold) / s.fade_out
    } else {
        0.0
    }
}

/// Steps the server can play: at least one, times are finite and not negative, and the loop takes time.
pub fn check_steps(steps: &[Step]) -> Result<(), String> {
    if steps.is_empty() {
        return Err("no steps".into());
    }
    if let Some(s) = steps.iter().find(|s| [s.fade_in, s.hold, s.fade_out].iter().any(|t| !t.is_finite() || *t < 0.0)) {
        return Err(format!("step '{}': times must be 0 or more seconds", s.scene));
    }
    if steps.iter().map(|s| s.fade_in + s.hold).sum::<f64>() <= 0.0 {
        return Err("all steps take 0 seconds".into());
    }
    Ok(())
}

impl Live {
    pub fn new(fixtures: Vec<Fixture>, functions: Vec<Function>) -> Self {
        let mut live = Self {
            fixtures,
            faders: [0; UNIVERSE],
            functions,
            levels: Levels::new(),
            layers: Vec::new(),
            before_edit: None,
            started: HashMap::new(),
            master: 255,
            blackout: false,
            panel: Vec::new(),
        };
        live.relayer();
        live
    }

    fn relayer(&mut self) {
        self.layers = self
            .functions
            .iter()
            .map(|f| match f {
                Function::Scene { values, .. } => resolve(values, &self.fixtures).0,
                Function::Chaser { .. } => Vec::new(),
            })
            .collect();
    }

    fn level(&self, name: &str) -> u8 {
        self.levels.get(name).copied().unwrap_or(0)
    }

    /// What goes out on the wire right now.
    pub fn output(&self) -> [u8; UNIVERSE] {
        self.output_at(Instant::now())
    }

    fn output_at(&self, now: Instant) -> [u8; UNIVERSE] {
        let mut layers = Vec::new();
        for (f, scene) in self.functions.iter().zip(&self.layers) {
            let level = self.level(f.name());
            if level == 0 {
                continue;
            }
            match f {
                Function::Scene { .. } => layers.push((scene.as_slice(), level)),
                Function::Chaser { name, steps } => {
                    let t = self.started.get(name).map_or(0.0, |s| now.saturating_duration_since(*s).as_secs_f64());
                    for (step, env) in steps.iter().zip(step_envelopes(steps, t)) {
                        // steps name scenes; anything else or a missing scene is skipped
                        let i = self.functions.iter().position(|f| matches!(f, Function::Scene { name, .. } if *name == step.scene));
                        if let Some(i) = i {
                            layers.push((self.layers[i].as_slice(), (f64::from(level) * env).round() as u8));
                        }
                    }
                }
            }
        }
        let mut out = merge(&self.faders, layers);
        // shortcut: scales every channel, strobe and mode channels too; scale only intensity once fixtures mark it
        let master = if self.blackout { 0 } else { self.master };
        if master < 255 {
            out.iter_mut().for_each(|v| *v = scale(*v, master));
        }
        out
    }

    /// False if `ch` is out of range.
    pub fn set(&mut self, ch: u16, v: u8) -> bool {
        match self.faders.get_mut(usize::from(ch)) {
            Some(slot) => {
                *slot = v;
                true
            }
            None => false,
        }
    }

    pub fn clear(&mut self) {
        self.faders = [0; UNIVERSE];
    }

    /// Store the current fader values of the named fixtures (all their channels, zeros included)
    /// as scene `name`, replacing a scene of that name.
    pub fn record(&mut self, name: &str, fixtures: &[String]) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("scene name is empty".into());
        }
        let mut values = SceneValues::new();
        for fixture in self.fixtures.iter().filter(|f| fixtures.contains(&f.name)) {
            let first = usize::from(fixture.address) - 1;
            let channels = fixture.channels.iter().cloned().zip(self.faders[first..].iter().copied());
            values.insert(fixture.name.clone(), channels.collect());
        }
        if values.is_empty() {
            return Err(format!("scene '{name}': none of the fixtures {fixtures:?} is patched"));
        }
        self.store(Function::Scene { name: name.to_owned(), values })
    }

    /// Store chaser `name`, replacing a chaser of that name. Its steps must name existing scenes.
    pub fn record_chaser(&mut self, name: &str, steps: Vec<Step>) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("chaser name is empty".into());
        }
        check_steps(&steps).map_err(|e| format!("chaser '{name}': {e}"))?;
        let is_scene = |n: &str| self.functions.iter().any(|f| matches!(f, Function::Scene { name, .. } if name == n));
        if let Some(s) = steps.iter().find(|s| !is_scene(&s.scene)) {
            return Err(format!("chaser '{name}': no scene '{}'", s.scene));
        }
        self.store(Function::Chaser { name: name.to_owned(), steps })
    }

    /// Add `function`, or replace the one with its name if that is of the same type.
    fn store(&mut self, function: Function) -> Result<(), String> {
        match self.functions.iter_mut().find(|f| f.name() == function.name()) {
            Some(existing) if existing.kind() != function.kind() => {
                return Err(format!("'{}' is already a {}", function.name(), existing.kind().to_lowercase()));
            }
            Some(existing) => *existing = function,
            None => self.functions.push(function),
        }
        self.relayer();
        Ok(())
    }

    /// Start editing: remember the faders for `edit_end`, then put the function's values on them (nothing for a
    /// new function, `None`); other faders stay. False if there is no such function. Starting again keeps the
    /// first remembered faders.
    pub fn edit_start(&mut self, name: Option<&str>) -> bool {
        let i = match name.map(|n| self.functions.iter().position(|f| f.name() == n)) {
            Some(None) => return false,
            found => found.flatten(),
        };
        self.before_edit.get_or_insert(self.faders);
        let Some(i) = i else { return true };
        for &(ch, v) in &self.layers[i] {
            self.faders[ch] = v; // in range: the patch was checked at startup
        }
        true
    }

    /// Faders back to before editing started. False if nothing was being edited.
    pub fn edit_end(&mut self) -> bool {
        match self.before_edit.take() {
            Some(faders) => {
                self.faders = faders;
                true
            }
            None => false,
        }
    }

    /// Rename function `from` to `to`, and everything that refers to it by name: chaser steps, panel widgets,
    /// its level and a running chaser's start. Refused if `to` is empty or taken, or `from` doesn't exist.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        let to = to.trim();
        if to.is_empty() {
            return Err("name is empty".into());
        }
        if to != from && self.functions.iter().any(|f| f.name() == to) {
            return Err(format!("'{to}' already exists"));
        }
        let Some(function) = self.functions.iter_mut().find(|f| f.name() == from) else {
            return Err(format!("no function '{from}'"));
        };
        match function {
            Function::Scene { name, .. } | Function::Chaser { name, .. } => *name = to.to_owned(),
        }
        let follow = |n: &mut String| {
            if n == from {
                *n = to.to_owned();
            }
        };
        for f in &mut self.functions {
            if let Function::Chaser { steps, .. } = f {
                steps.iter_mut().for_each(|s| follow(&mut s.scene));
            }
        }
        for w in &mut self.panel {
            match w {
                Widget::Button { function, .. } | Widget::Fader { function, .. } => follow(function),
                Widget::Solo { buttons, .. } => buttons.iter_mut().for_each(|b| follow(&mut b.function)),
            }
        }
        if let Some(level) = self.levels.remove(from) {
            self.levels.insert(to.to_owned(), level);
        }
        if let Some(start) = self.started.remove(from) {
            self.started.insert(to.to_owned(), start);
        }
        Ok(())
    }

    /// False if there is no such function.
    pub fn delete(&mut self, name: &str) -> bool {
        let before = self.functions.len();
        self.functions.retain(|f| f.name() != name);
        self.levels.remove(name);
        self.started.remove(name);
        self.relayer();
        self.functions.len() != before
    }

    /// False if there is no such function.
    pub fn set_level(&mut self, name: &str, level: u8) -> bool {
        if !self.functions.iter().any(|f| f.name() == name) {
            return false;
        }
        // a chaser starts at its first step whenever it comes up from 0
        if level == 0 {
            self.started.remove(name);
        } else if self.level(name) == 0 {
            self.started.insert(name.to_owned(), Instant::now());
        }
        self.levels.insert(name.to_owned(), level);
        true
    }

    pub fn full(&self) -> ServerMsg {
        ServerMsg::Full {
            values: self.faders.to_vec(),
            output: self.output().to_vec(),
            fixtures: self.fixtures.clone(),
            functions: self.functions.clone(),
            levels: self.levels.clone(),
            master: self.master,
            blackout: self.blackout,
            panel: self.panel.clone(),
        }
    }

    pub fn functions_msg(&self) -> ServerMsg {
        ServerMsg::Functions { functions: self.functions.clone(), levels: self.levels.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn led(name: &str, address: u16) -> Fixture {
        Fixture { name: name.into(), model: "m".into(), address, channels: vec!["Dimmer".into(), "Red".into()] }
    }

    fn live() -> Live {
        Live::new(vec![led("A", 1), led("B", 3)], vec![])
    }

    fn scene_values(live: &Live, i: usize) -> &SceneValues {
        match &live.functions[i] {
            Function::Scene { values, .. } => values,
            other => panic!("not a scene: {other:?}"),
        }
    }

    #[test]
    fn resolve_maps_names_to_channels_and_reports_missing() {
        let mut values = SceneValues::new();
        for (f, c, v) in [("B", "Red", 7), ("A", "Dimmer", 5), ("A", "Blue", 1), ("C", "Dimmer", 1)] {
            values.entry(f.into()).or_default().insert(c.into(), v);
        }
        let (out, missing) = resolve(&values, &[led("A", 1), led("B", 9)]);
        assert_eq!(out, [(0, 5), (9, 7)]);
        assert_eq!(missing, ["A/Blue", "C"]);
    }

    #[test]
    fn merge_is_htp_with_scaled_levels() {
        let mut faders = [0u8; UNIVERSE];
        faders[0] = 100;
        faders[1] = 200;
        let red: &[(usize, u8)] = &[(0, 255), (1, 50), (2, 255)];
        let off: &[(usize, u8)] = &[(3, 255)];

        let out = merge(&faders, [(red, 255), (off, 0)]);
        assert_eq!(&out[..4], &[255, 200, 255, 0]); // layer wins ch 0, fader wins ch 1, level 0 ignored

        let out = merge(&faders, [(red, 128)]);
        assert_eq!(&out[..3], &[128, 200, 128]); // 255 at level 128 = 128, still below the fader on ch 1

        assert_eq!(merge(&faders, []), faders);
    }

    #[test]
    fn record_takes_all_channels_of_the_picked_fixtures() {
        let mut live = live();
        live.set(0, 200); // A Dimmer
        live.set(2, 50); // B Dimmer, not picked
        live.record(" wash ", &["A".into(), "nope".into()]).unwrap();

        assert_eq!(live.functions[0].name(), "wash");
        let values = scene_values(&live, 0);
        assert_eq!(values.keys().collect::<Vec<_>>(), ["A"]);
        assert_eq!(values["A"]["Dimmer"], 200);
        assert_eq!(values["A"]["Red"], 0); // zeros are recorded too

        assert!(live.record("x", &["nope".into()]).is_err());
        assert!(live.record("  ", &["A".into()]).is_err());
    }

    #[test]
    fn scene_plays_at_its_level_and_survives_clear() {
        let mut live = live();
        live.set(1, 255); // A Red
        live.record("red", &["A".into()]).unwrap();
        live.clear();
        assert_eq!(live.output()[1], 0); // level 0: off

        assert!(live.set_level("red", 255));
        assert_eq!(live.output()[1], 255);
        assert!(!live.set_level("nope", 255));

        live.record("red", &["A".into()]).unwrap(); // overwrite with cleared faders, level kept
        assert_eq!(live.functions.len(), 1);
        assert_eq!(live.output()[1], 0);

        live.set(1, 255);
        live.record("red", &["A".into()]).unwrap();
        live.clear();
        live.set(2, 9); // B Dimmer, not in the scene
        assert!(live.edit_start(Some("red")));
        assert_eq!(&live.faders[..3], &[0, 255, 9]); // scene channels loaded, others untouched
        assert!(!live.edit_start(Some("nope")));
        live.set(1, 7); // edit
        assert!(live.edit_start(None)); // starting again keeps the first backup
        assert!(live.edit_end());
        assert_eq!(&live.faders[..3], &[0, 0, 9]); // back to before editing
        assert!(!live.edit_end());

        assert!(live.delete("red"));
        assert!(!live.delete("red"));
        assert!(live.levels.is_empty());
    }

    fn step(scene: &str, fade_in: f64, hold: f64, fade_out: f64) -> Step {
        Step { scene: scene.into(), fade_in, hold, fade_out }
    }

    #[test]
    fn step_envelopes_fade_hold_and_loop() {
        // a: up in 1 s, hold 1 s, down in 1 s while b holds 2 s; one loop = 4 s
        let steps = [step("a", 1.0, 1.0, 1.0), step("b", 0.0, 2.0, 0.0)];
        let at = |t| step_envelopes(&steps, t);
        assert_eq!(at(0.0), [0.0, 0.0]);
        assert_eq!(at(0.5), [0.5, 0.0]);
        assert_eq!(at(1.5), [1.0, 0.0]);
        assert_eq!(at(2.5), [0.5, 1.0]); // a fades out over b
        assert_eq!(at(3.5), [0.0, 1.0]);
        assert_eq!(at(4.5), [0.5, 0.0]); // second loop
        // b's fade out runs across the loop end, but only once b has played
        let steps = [step("a", 0.0, 1.0, 0.0), step("b", 0.0, 1.0, 1.0)];
        assert_eq!(step_envelopes(&steps, 2.5), [1.0, 0.5]);
        assert_eq!(step_envelopes(&steps, 0.5), [1.0, 0.0]);
        assert_eq!(step_envelopes(&[step("a", 0.0, 0.0, 1.0)], 1.0), [0.0]); // loop of 0 s: dark, no panic
    }

    #[test]
    fn chaser_records_checks_and_plays() {
        let mut live = live();
        live.set(1, 255); // A Red
        live.record("red", &["A".into()]).unwrap();
        live.clear();
        live.set(3, 255); // B Red
        live.record("blue", &["B".into()]).unwrap();
        live.clear();

        assert!(live.record_chaser("chase", vec![]).is_err());
        assert!(live.record_chaser("chase", vec![step("nope", 0.0, 1.0, 0.0)]).is_err());
        assert!(live.record_chaser("chase", vec![step("red", -1.0, 1.0, 0.0)]).is_err());
        assert!(live.record_chaser("red", vec![step("blue", 0.0, 1.0, 0.0)]).is_err()); // a scene's name
        live.record_chaser(" chase ", vec![step("red", 0.0, 1.0, 0.0), step("blue", 0.0, 1.0, 0.0)]).unwrap();
        assert!(live.record("chase", &["A".into()]).is_err()); // and the other way round
        assert_eq!(live.functions[2].name(), "chase");

        assert!(live.set_level("chase", 255));
        let t0 = live.started["chase"];
        let at = |live: &Live, s: f64| live.output_at(t0 + std::time::Duration::from_secs_f64(s));
        assert_eq!(&at(&live, 0.5)[..4], &[0, 255, 0, 0]); // step 1: red
        assert_eq!(&at(&live, 1.5)[..4], &[0, 0, 0, 255]); // step 2: blue
        assert_eq!(&at(&live, 2.5)[..4], &[0, 255, 0, 0]); // looped

        live.set_level("chase", 128); // level scales, the run goes on
        assert_eq!(live.started["chase"], t0);
        assert_eq!(at(&live, 0.5)[1], 128);
        live.set_level("chase", 0);
        assert!(!live.started.contains_key("chase"));
        live.set_level("chase", 255);
        assert!(live.started["chase"] >= t0); // starts over

        assert!(live.delete("red")); // a step whose scene is gone is skipped
        assert_eq!(&at(&live, 0.5)[..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn master_scales_and_blackout_darkens_everything() {
        let mut live = live();
        live.set(0, 200); // fader
        live.set(1, 255);
        live.record("red", &["A".into()]).unwrap();
        live.clear();
        live.set_level("red", 255); // function
        live.set(2, 100);

        live.master = 128;
        assert_eq!(&live.output()[..3], &[100, 128, 50]); // faders and functions alike
        live.blackout = true;
        assert_eq!(live.output(), [0; UNIVERSE]);
        live.blackout = false; // the same look comes back
        assert_eq!(&live.output()[..3], &[100, 128, 50]);
        assert_eq!(live.faders[2], 100); // neither touched the faders
    }

    #[test]
    fn rename_takes_every_reference_along() {
        let mut live = live();
        live.set(1, 255);
        live.record("red", &["A".into()]).unwrap();
        live.record("blue", &["B".into()]).unwrap();
        live.clear();
        live.record_chaser("chase", vec![step("red", 0.0, 1.0, 0.0), step("blue", 0.0, 1.0, 0.0)]).unwrap();
        live.panel = vec![
            Widget::Button { label: String::new(), function: "red".into(), flash: false, color: String::new() },
            Widget::Solo {
                label: String::new(),
                buttons: vec![discopult_protocol::SoloButton { label: String::new(), function: "red".into(), color: String::new() }],
            },
        ];
        live.set_level("red", 200);

        assert!(live.rename("red", "blue").is_err()); // taken
        assert!(live.rename("red", " ").is_err());
        assert!(live.rename("nope", "x").is_err());
        live.rename("red", " warm red ").unwrap();

        assert_eq!(live.functions[0].name(), "warm red");
        let Function::Chaser { steps, .. } = &live.functions[2] else { panic!("not a chaser") };
        assert_eq!(steps[0].scene, "warm red");
        assert_eq!(steps[1].scene, "blue"); // others untouched
        assert!(matches!(&live.panel[0], Widget::Button { function, .. } if function == "warm red"));
        assert!(matches!(&live.panel[1], Widget::Solo { buttons, .. } if buttons[0].function == "warm red"));
        assert_eq!(live.levels.get("warm red"), Some(&200));
        assert!(!live.levels.contains_key("red"));
        assert!(live.started.contains_key("warm red"));
        assert_eq!(live.output()[1], 200); // still playing under its new name
        live.rename("warm red", "warm red").unwrap(); // unchanged name is fine
    }
}

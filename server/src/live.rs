//! Everything that changes while running: faders, functions and their levels, and the output merge.

use discopult_protocol::{Fixture, Function, Levels, SceneValues, ServerMsg, UNIVERSE};

pub struct Live {
    pub fixtures: Vec<Fixture>,
    pub faders: [u8; UNIVERSE],
    pub functions: Vec<Function>,
    pub levels: Levels,
    /// DMX values per function, same order as `functions`; recomputed when functions change.
    /// shortcut: static per function, fine for scenes; sequences will compute theirs per tick
    layers: Vec<Vec<(usize, u8)>>,
    /// Faders from before editing started; put back when editing ends.
    before_edit: Option<[u8; UNIVERSE]>,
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
                // rounded v * level / 255
                let scaled = ((u16::from(v) * u16::from(level) + 127) / 255) as u8;
                *o = (*o).max(scaled);
            }
        }
    }
    out
}

impl Live {
    pub fn new(fixtures: Vec<Fixture>, functions: Vec<Function>) -> Self {
        let mut live = Self { fixtures, faders: [0; UNIVERSE], functions, levels: Levels::new(), layers: Vec::new(), before_edit: None };
        live.relayer();
        live
    }

    fn relayer(&mut self) {
        self.layers = self
            .functions
            .iter()
            .map(|f| match f {
                Function::Scene { values, .. } => resolve(values, &self.fixtures).0,
            })
            .collect();
    }

    fn level(&self, name: &str) -> u8 {
        self.levels.get(name).copied().unwrap_or(0)
    }

    /// What goes out on the wire right now.
    pub fn output(&self) -> [u8; UNIVERSE] {
        let levels = self.functions.iter().map(|f| self.level(f.name()));
        merge(&self.faders, self.layers.iter().map(Vec::as_slice).zip(levels))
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
        let scene = Function::Scene { name: name.to_owned(), values };
        // shortcut: overwrites whatever has that name; once sequences exist, refuse to overwrite a non-scene
        match self.functions.iter_mut().find(|f| f.name() == name) {
            Some(existing) => *existing = scene,
            None => self.functions.push(scene),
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

    /// False if there is no such function.
    pub fn delete(&mut self, name: &str) -> bool {
        let before = self.functions.len();
        self.functions.retain(|f| f.name() != name);
        self.levels.remove(name);
        self.relayer();
        self.functions.len() != before
    }

    /// False if there is no such function.
    pub fn set_level(&mut self, name: &str, level: u8) -> bool {
        if !self.functions.iter().any(|f| f.name() == name) {
            return false;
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
}

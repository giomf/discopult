//! Everything that changes while running: faders, scenes and their levels.

use discopult_protocol::{Fixture, Levels, Scene, ServerMsg, UNIVERSE, merge, resolve};

pub struct Live {
    pub fixtures: Vec<Fixture>,
    pub faders: [u8; UNIVERSE],
    pub scenes: Vec<Scene>,
    pub levels: Levels,
    /// `resolve`d DMX values per scene, same order as `scenes`; recomputed when scenes change.
    resolved: Vec<Vec<(usize, u8)>>,
}

impl Live {
    pub fn new(fixtures: Vec<Fixture>, scenes: Vec<Scene>) -> Self {
        let mut live = Self { fixtures, faders: [0; UNIVERSE], scenes, levels: Levels::new(), resolved: Vec::new() };
        live.reresolve();
        live
    }

    fn reresolve(&mut self) {
        self.resolved = self.scenes.iter().map(|s| resolve(s, &self.fixtures).0).collect();
    }

    /// What goes out on the wire right now.
    pub fn output(&self) -> [u8; UNIVERSE] {
        let levels = self.scenes.iter().map(|s| self.levels.get(&s.name).copied().unwrap_or(0));
        merge(&self.faders, self.resolved.iter().map(Vec::as_slice).zip(levels))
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
        let mut scene = Scene { name: name.to_owned(), values: Default::default() };
        for fixture in self.fixtures.iter().filter(|f| fixtures.contains(&f.name)) {
            let first = usize::from(fixture.address) - 1;
            let channels = fixture.channels.iter().cloned().zip(self.faders[first..].iter().copied());
            scene.values.insert(fixture.name.clone(), channels.collect());
        }
        if scene.values.is_empty() {
            return Err(format!("scene '{name}': none of the fixtures {fixtures:?} is patched"));
        }
        match self.scenes.iter_mut().find(|s| s.name == name) {
            Some(existing) => *existing = scene,
            None => self.scenes.push(scene),
        }
        self.reresolve();
        Ok(())
    }

    /// False if there is no such scene.
    pub fn delete(&mut self, name: &str) -> bool {
        let before = self.scenes.len();
        self.scenes.retain(|s| s.name != name);
        self.levels.remove(name);
        self.reresolve();
        self.scenes.len() != before
    }

    /// False if there is no such scene.
    pub fn set_level(&mut self, name: &str, level: u8) -> bool {
        if !self.scenes.iter().any(|s| s.name == name) {
            return false;
        }
        self.levels.insert(name.to_owned(), level);
        true
    }

    pub fn full(&self) -> ServerMsg {
        ServerMsg::Full {
            values: self.faders.to_vec(),
            fixtures: self.fixtures.clone(),
            scenes: self.scenes.clone(),
            levels: self.levels.clone(),
        }
    }

    pub fn scenes_msg(&self) -> ServerMsg {
        ServerMsg::Scenes { scenes: self.scenes.clone(), levels: self.levels.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> Live {
        let led = |name: &str, address| Fixture {
            name: name.into(),
            model: "m".into(),
            address,
            channels: vec!["Dimmer".into(), "Red".into()],
        };
        Live::new(vec![led("A", 1), led("B", 3)], vec![])
    }

    #[test]
    fn record_takes_all_channels_of_the_picked_fixtures() {
        let mut live = live();
        live.set(0, 200); // A Dimmer
        live.set(2, 50); // B Dimmer, not picked
        live.record(" wash ", &["A".into(), "nope".into()]).unwrap();

        let scene = &live.scenes[0];
        assert_eq!(scene.name, "wash");
        assert_eq!(scene.values.keys().collect::<Vec<_>>(), ["A"]);
        assert_eq!(scene.values["A"]["Dimmer"], 200);
        assert_eq!(scene.values["A"]["Red"], 0); // zeros are recorded too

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
        assert_eq!(live.scenes.len(), 1);
        assert_eq!(live.output()[1], 0);

        assert!(live.delete("red"));
        assert!(!live.delete("red"));
        assert!(live.levels.is_empty());
    }
}

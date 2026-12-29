//! Everything that changes while running: faders, functions and their levels, and the output merge.

use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasher;
use std::time::{Duration, Instant};

use discopult_protocol::{
    ChannelKind, Direction, Fixture, Function, Levels, Panel, Pattern, SceneValues, ServerMsg, Step, UNIVERSE, Widget, check_pattern,
    check_speed, check_steps,
};

pub struct Live {
    /// The project's name; saved with the functions.
    pub name: String,
    pub fixtures: Vec<Fixture>,
    pub faders: [u8; UNIVERSE],
    /// Private: `layers` must follow every change, see `relayer`.
    functions: Vec<Function>,
    pub levels: Levels,
    /// DMX values per scene, same order as `functions` (empty for other types); recomputed when functions change.
    layers: Vec<Vec<(usize, u8)>>,
    /// When each fader was last changed, for switch channels where the most recent change wins; None = never.
    fader_since: [Option<Instant>; UNIVERSE],
    /// Per DMX channel: a switch channel (strobe, effect, generic) rather than brightness; from the patch.
    switch: [bool; UNIVERSE],
    /// Per DMX channel: dimmed by the grand master. A fixture's dimmer if it has one, else its colours: scaling both
    /// would dim twice (half master = a quarter of the light). Unpatched channels too.
    mastered: [bool; UNIVERSE],
    /// Per DMX channel: where "Clear faders" puts it; from the patch.
    home: [u8; UNIVERSE],
    /// The client editing, and the faders (and their change times) from before editing started; put back when
    /// that client ends the edit or leaves.
    before_edit: Option<(u64, [u8; UNIVERSE], [Option<Instant>; UNIVERSE])>,
    /// When each playing function went up from level 0, chasers run from there; and a random seed drawn then.
    started: HashMap<String, (Instant, u64)>,
    /// Grand master, scales the whole output; 255 = full. Live only, like levels.
    pub master: u8,
    /// Output dark while on.
    pub blackout: bool,
    /// The Show panel; saved with the functions.
    pub panel: Panel,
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
            match fixture.channels.iter().position(|c| c.name == *channel) {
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

/// Output of faders and playing functions. Brightness channels: the highest of the fader and every layer's value
/// scaled by its level (HTP). Switch channels (`switch[ch]`): the value of whatever changed last, fader or layer
/// (LTP), unscaled.
pub fn merge(
    faders: &[u8; UNIVERSE],
    fader_since: &[Option<Instant>; UNIVERSE],
    switch: &[bool; UNIVERSE],
    layers: &[Layer],
) -> [u8; UNIVERSE] {
    let mut out = *faders;
    let mut since = *fader_since;
    for layer in layers {
        for &(ch, v) in layer.values {
            if ch >= UNIVERSE {
                continue;
            }
            if !switch[ch] {
                out[ch] = out[ch].max(scale(v, layer.level));
            } else if let Some(t) = layer.since
                && since[ch].is_none_or(|s| t >= s)
            {
                out[ch] = v;
                since[ch] = Some(t);
            }
        }
    }
    out
}

/// What one playing function puts into the output.
pub struct Layer<'a> {
    pub values: &'a [(usize, u8)],
    /// Scales its brightness channels; 255 = full.
    pub level: u8,
    /// When it took effect, for switch channels; None leaves them alone (a chaser step that isn't current).
    pub since: Option<Instant>,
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

/// The step running `t` seconds after the chaser started, and when it began (seconds after the start). None if the
/// loop takes no time.
pub fn current_step(steps: &[Step], t: f64) -> Option<(usize, f64)> {
    let cycle: f64 = steps.iter().map(|s| s.fade_in + s.hold).sum();
    if cycle <= 0.0 {
        return None;
    }
    let pos = t % cycle;
    let mut start = 0.0;
    for (i, s) in steps.iter().enumerate() {
        let end = start + s.fade_in + s.hold;
        if pos < end {
            return Some((i, t - (pos - start)));
        }
        start = end;
    }
    None // only through rounding at the very end of the loop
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

/// Where the lit block of a pattern starts, position by position through lap `lap`. Forward, backward and random
/// wrap around the row; bounce stays inside it. Random shuffles by `seed` and the lap number, so every frame of a
/// lap agrees.
fn block_starts(n: usize, lit: usize, direction: Direction, seed: u64, lap: usize) -> Vec<usize> {
    match direction {
        Direction::Forward => (0..n).collect(),
        Direction::Backward => (0..n).rev().collect(),
        Direction::Bounce => {
            let last = n.saturating_sub(lit);
            (0..=last).chain((1..last).rev()).collect()
        }
        Direction::Random => {
            let mut order = shuffled(n, seed, lap);
            // a lap doesn't start where the last one ended: that fixture would just stay on
            if lap > 0 && n > 1 && order[0] == shuffled(n, seed, lap - 1)[n - 1] {
                order.swap(0, 1);
            }
            order
        }
    }
}

/// 0..n in an order picked by `seed` and `lap`: Fisher-Yates driven by splitmix64.
fn shuffled(n: usize, seed: u64, lap: usize) -> Vec<usize> {
    let mix = |x: u64| {
        let z = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let mut state = mix(seed ^ mix(lap as u64)); // mixed first, so neighbouring laps don't share a stream
    let mut order: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        order.swap(i, (mix(state) % (i as u64 + 1)) as usize);
    }
    order
}

/// What a pattern shows `t` seconds after it started: (fixture index, colour index, 0.0-1.0) for every fixture
/// that is lit. Like a chaser whose steps are the block's positions, lap after lap through the colours: each
/// position fades in and holds; then it fades out and, `wait` after that began, the next position starts (0 = they
/// cross over). A fixture in two positions in a row adds both up, so with a crossover of equal fades it stays full.
/// shortcut: a fade out longer than a whole round of colours is cut off after one round; fine for normal patterns
/// `seed` picks the random order; it is drawn anew each time the pattern starts.
pub fn pattern_spots(p: &Pattern, t: f64, seed: u64) -> Vec<(usize, usize, f64)> {
    let (n, lit) = (p.fixtures.len(), usize::from(p.lit));
    let period = p.fade_in + p.hold + p.wait; // a new position starts every period
    if n == 0 || p.colors.is_empty() || period <= 0.0 {
        return Vec::new();
    }
    let lap_len = block_starts(n, lit, p.direction, seed, 0).len(); // the same for every lap
    let position = Step { scene: String::new(), fade_in: p.fade_in, hold: p.hold, fade_out: p.fade_out };
    let latest = (t.max(0.0) / period) as usize;
    let mut spots: BTreeMap<(usize, usize), f64> = BTreeMap::new();
    // positions counted from the start, so each lap knows its number: the latest and those still fading out
    for j in (0..=latest).rev().take(lap_len * p.colors.len()) {
        let r = t - j as f64 * period;
        if r >= p.fade_in + p.hold + p.fade_out {
            break; // gone, and so are all before it
        }
        let env = envelope(&position, r);
        if env <= 0.0 {
            continue;
        }
        let lap = j / lap_len;
        let start = block_starts(n, lit, p.direction, seed, lap)[j % lap_len];
        for i in (start..start + lit.min(n)).map(|i| i % n) {
            *spots.entry((i, lap % p.colors.len())).or_default() += env;
        }
    }
    spots.into_iter().map(|((i, c), env)| (i, c, env.min(1.0))).collect()
}

/// A fixture in a pattern colour: its dimmers full, its colour channels as `mix` says (missing ones 0). Switch
/// channels aren't touched.
fn color_values(fixture: &Fixture, mix: &BTreeMap<String, u8>) -> Vec<(usize, u8)> {
    let first = usize::from(fixture.address) - 1;
    fixture
        .channels
        .iter()
        .enumerate()
        .filter_map(|(i, c)| match c.kind {
            ChannelKind::Intensity => Some((first + i, 255)),
            ChannelKind::Color { .. } => Some((first + i, mix.get(&c.name).copied().unwrap_or(0))),
            _ => None,
        })
        .collect()
}

/// `from` turned `amount` (0.0-1.0) of the way into `to`, channel by channel.
fn blend(from: &BTreeMap<String, u8>, to: &BTreeMap<String, u8>, amount: f64) -> BTreeMap<String, u8> {
    from.keys()
        .chain(to.keys())
        .map(|name| {
            let (a, b) = (from.get(name).copied().unwrap_or(0), to.get(name).copied().unwrap_or(0));
            (name.clone(), (f64::from(a) + (f64::from(b) - f64::from(a)) * amount).round() as u8)
        })
        .collect()
}

impl Live {
    pub fn new(fixtures: Vec<Fixture>, functions: Vec<Function>) -> Self {
        // unpatched channels count as brightness: in the DMX view they behave as before
        let (mut switch, mut mastered, mut home) = ([false; UNIVERSE], [true; UNIVERSE], [0; UNIVERSE]);
        for f in &fixtures {
            let has_dimmer = f.channels.iter().any(|c| c.kind == ChannelKind::Intensity);
            for (i, c) in f.channels.iter().enumerate() {
                let ch = usize::from(f.address) - 1 + i; // in range: the patch was checked at startup
                switch[ch] = !c.kind.is_brightness();
                mastered[ch] = match c.kind {
                    ChannelKind::Intensity => true,
                    ChannelKind::Color { .. } => !has_dimmer,
                    _ => false,
                };
                home[ch] = c.home;
            }
        }
        let mut live = Self {
            name: String::new(),
            fixtures,
            faders: home,
            functions,
            levels: Levels::new(),
            layers: Vec::new(),
            fader_since: [None; UNIVERSE],
            switch,
            mastered,
            home,
            before_edit: None,
            started: HashMap::new(),
            master: 255,
            blackout: false,
            panel: Panel::new(),
        };
        live.relayer();
        live
    }

    /// Run another project from here on. Nothing of it plays yet and the faders are at home; master and blackout stay.
    pub fn replace(&mut self, new: Live) {
        *self = Self { master: self.master, blackout: self.blackout, ..new };
    }

    fn relayer(&mut self) {
        self.layers = self
            .functions
            .iter()
            .map(|f| match f {
                Function::Scene { values, .. } => resolve(values, &self.fixtures).0,
                Function::Chaser { .. } | Function::Pattern { .. } => Vec::new(),
            })
            .collect();
    }

    pub fn functions(&self) -> &[Function] {
        &self.functions
    }

    fn level(&self, name: &str) -> u8 {
        self.levels.get(name).copied().unwrap_or(0)
    }

    /// What goes out on the wire right now.
    pub fn output(&self) -> [u8; UNIVERSE] {
        self.output_at(Instant::now())
    }

    fn output_at(&self, now: Instant) -> [u8; UNIVERSE] {
        // patterns make their values per frame; they live here so the layers can borrow them
        let mut made: Vec<(Vec<(usize, u8)>, u8)> = Vec::new();
        let mut layers = Vec::new();
        for (f, scene) in self.functions.iter().zip(&self.layers) {
            let level = self.level(f.name());
            if level == 0 {
                continue;
            }
            let (start, seed) = self.started.get(f.name()).copied().unwrap_or((now, 0));
            match f {
                Function::Scene { .. } => layers.push(Layer { values: scene, level, since: Some(start) }),
                Function::Chaser { steps, speed, .. } => {
                    // programmed seconds: real seconds times the speed
                    let t = now.saturating_duration_since(start).as_secs_f64() * speed;
                    // switch channels come from the current step only, from the moment it began: they snap
                    let current = current_step(steps, t);
                    for (i, (step, env)) in steps.iter().zip(step_envelopes(steps, t)).enumerate() {
                        // steps name scenes; anything else or a missing scene is skipped
                        let Some(s) = self.functions.iter().position(|f| matches!(f, Function::Scene { name, .. } if *name == step.scene))
                        else {
                            continue;
                        };
                        let since = current.filter(|(c, _)| *c == i).map(|(_, began)| start + Duration::from_secs_f64(began / speed));
                        layers.push(Layer { values: &self.layers[s], level: (f64::from(level) * env).round() as u8, since });
                    }
                }
                Function::Pattern { pattern, .. } => {
                    let t = now.saturating_duration_since(start).as_secs_f64() * pattern.speed;
                    let spots = pattern_spots(pattern, t, seed);
                    // a fixture no longer in the patch is skipped
                    let fixture = |i: usize| self.fixtures.iter().find(|f| f.name == pattern.fixtures[i]);
                    match &pattern.background {
                        None => {
                            for (i, c, env) in spots {
                                let Some(fixture) = fixture(i) else { continue };
                                made.push((color_values(fixture, &pattern.colors[c].mix), (f64::from(level) * env).round() as u8));
                            }
                        }
                        // every fixture of the row: the background, blended towards the strongest colour on it
                        Some(background) => {
                            for i in 0..pattern.fixtures.len() {
                                let Some(fixture) = fixture(i) else { continue };
                                let top = spots.iter().filter(|s| s.0 == i).max_by(|a, b| a.2.total_cmp(&b.2));
                                let mix = match top {
                                    Some(&(_, c, env)) => blend(&background.mix, &pattern.colors[c].mix, env),
                                    None => background.mix.clone(),
                                };
                                made.push((color_values(fixture, &mix), level));
                            }
                        }
                    }
                }
            }
        }
        // switch channels are left alone (since: None): a pattern only sets dimmers and colours
        layers.extend(made.iter().map(|(values, level)| Layer { values, level: *level, since: None }));
        let mut out = merge(&self.faders, &self.fader_since, &self.switch, &layers);
        // switch channels are never touched (a strobe or mode scaled would change what it does). Blackout darkens every
        // brightness channel, so nothing glows; the master dims through the dimmer where there is one
        for ch in 0..UNIVERSE {
            if self.blackout && !self.switch[ch] {
                out[ch] = 0;
            } else if self.mastered[ch] {
                out[ch] = scale(out[ch], self.master);
            }
        }
        out
    }

    /// False if `ch` is out of range.
    pub fn set(&mut self, ch: u16, v: u8) -> bool {
        let ch = usize::from(ch);
        if ch >= UNIVERSE {
            return false;
        }
        self.faders[ch] = v;
        self.fader_since[ch] = Some(Instant::now());
        true
    }

    /// Every fader to its home value (0 unless the fixture file says, e.g. a strobe's "open"); as a change,
    /// so it also wins over switch channels that playing functions set before.
    pub fn clear(&mut self) {
        self.faders = self.home;
        self.fader_since = [Some(Instant::now()); UNIVERSE];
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
            let channels = fixture.channels.iter().map(|c| c.name.clone()).zip(self.faders[first..].iter().copied());
            values.insert(fixture.name.clone(), channels.collect());
        }
        if values.is_empty() {
            return Err(format!("scene '{name}': none of the fixtures {fixtures:?} is patched"));
        }
        self.store(Function::Scene { name: name.to_owned(), values })
    }

    /// Store chaser `name`, replacing a chaser of that name. Its steps must name existing scenes.
    pub fn record_chaser(&mut self, name: &str, steps: Vec<Step>, speed: f64) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("chaser name is empty".into());
        }
        check_steps(&steps).and(check_speed(speed)).map_err(|e| format!("chaser '{name}': {e}"))?;
        let is_scene = |n: &str| self.functions.iter().any(|f| matches!(f, Function::Scene { name, .. } if name == n));
        if let Some(s) = steps.iter().find(|s| !is_scene(&s.scene)) {
            return Err(format!("chaser '{name}': no scene '{}'", s.scene));
        }
        self.store(Function::Chaser { name: name.to_owned(), steps, speed })
    }

    /// Store pattern `name`, replacing a pattern of that name. Its fixtures must be patched.
    pub fn record_pattern(&mut self, name: &str, pattern: Pattern) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("pattern name is empty".into());
        }
        check_pattern(&pattern).map_err(|e| format!("pattern '{name}': {e}"))?;
        if let Some(f) = pattern.fixtures.iter().find(|n| !self.fixtures.iter().any(|f| f.name == **n)) {
            return Err(format!("pattern '{name}': fixture '{f}' is not patched"));
        }
        self.store(Function::Pattern { name: name.to_owned(), pattern })
    }

    /// Add `function`, or replace the one with its name if that is of the same type.
    fn store(&mut self, function: Function) -> Result<(), String> {
        match self.functions.iter_mut().find(|f| f.name() == function.name()) {
            Some(existing) if existing.kind() != function.kind() => {
                return Err(format!("'{}' is already a {}", function.name(), existing.kind().to_lowercase()));
            }
            Some(existing) => {
                // a new speed while it runs: it goes on from where it is, faster or slower, instead of jumping
                let (old, new) = (existing.speed(), function.speed());
                if let Some((start, _)) = self.started.get_mut(function.name())
                    && old != new
                {
                    let now = Instant::now();
                    if let Some(s) = now.checked_sub(now.saturating_duration_since(*start).mul_f64(old / new)) {
                        *start = s;
                    }
                }
                *existing = function
            }
            None => self.functions.push(function),
        }
        self.relayer();
        Ok(())
    }

    /// Start editing: remember the faders for `edit_end`, then put the function's values on them (nothing for a
    /// new function, `None`); other faders stay. False if there is no such function. Starting again keeps the
    /// first remembered faders; the edit then belongs to client `by`, the one who started last.
    pub fn edit_start(&mut self, name: Option<&str>, by: u64) -> bool {
        let i = match name.map(|n| self.functions.iter().position(|f| f.name() == n)) {
            Some(None) => return false,
            found => found.flatten(),
        };
        match &mut self.before_edit {
            Some((owner, ..)) => *owner = by,
            None => self.before_edit = Some((by, self.faders, self.fader_since)),
        }
        let Some(i) = i else { return true };
        let now = Instant::now();
        for &(ch, v) in &self.layers[i] {
            self.faders[ch] = v; // in range: the patch was checked at startup
            self.fader_since[ch] = Some(now);
        }
        true
    }

    /// Faders back to before editing started. False, and nothing changes, if client `by` isn't the one editing.
    pub fn edit_end(&mut self, by: u64) -> bool {
        match self.before_edit {
            Some((owner, faders, since)) if owner == by => {
                self.faders = faders;
                self.fader_since = since;
                self.before_edit = None;
                true
            }
            _ => false,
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
            Function::Scene { name, .. } | Function::Chaser { name, .. } | Function::Pattern { name, .. } => {
                *name = to.to_owned()
            }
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
        for w in &mut self.panel.widgets {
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

    /// Delete every function.
    pub fn clear_functions(&mut self) {
        self.functions.clear();
        self.levels.clear();
        self.started.clear();
        self.relayer();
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
            // std's per-instance random hash keys: a fresh random seed without a dependency
            let seed = std::hash::RandomState::new().hash_one(name);
            self.started.insert(name.to_owned(), (Instant::now(), seed));
        }
        self.levels.insert(name.to_owned(), level);
        true
    }

    pub fn full(&self) -> ServerMsg {
        ServerMsg::Full {
            name: self.name.clone(),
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
    use discopult_protocol::Channel;

    fn channel(name: &str, kind: ChannelKind) -> Channel {
        Channel { name: name.into(), kind, home: 0 }
    }

    fn led(name: &str, address: u16) -> Fixture {
        let red = ChannelKind::Color { color: "#ff0000".into() };
        Fixture {
            name: name.into(),
            model: "m".into(),
            address,
            channels: vec![channel("Dimmer", ChannelKind::Intensity), channel("Red", red)],
        }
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

        let (never, brightness) = ([None; UNIVERSE], [false; UNIVERSE]);
        let layer = |values, level| Layer { values, level, since: Some(Instant::now()) };

        let out = merge(&faders, &never, &brightness, &[layer(red, 255), layer(off, 0)]);
        assert_eq!(&out[..4], &[255, 200, 255, 0]); // layer wins ch 0, fader wins ch 1, level 0 ignored

        let out = merge(&faders, &never, &brightness, &[layer(red, 128)]);
        assert_eq!(&out[..3], &[128, 200, 128]); // 255 at level 128 = 128, still below the fader on ch 1

        assert_eq!(merge(&faders, &never, &brightness, &[]), faders);
    }

    #[test]
    fn merge_switch_channels_take_the_latest_change_unscaled() {
        let t0 = Instant::now();
        let at = |s: u64| Some(t0 + Duration::from_secs(s));
        let mut switch = [false; UNIVERSE];
        switch[0] = true;
        let mut faders = [0u8; UNIVERSE];
        faders[0] = 200;
        let a: &[(usize, u8)] = &[(0, 10)];
        let b: &[(usize, u8)] = &[(0, 20)];
        let since = |fader| {
            let mut s = [None; UNIVERSE];
            s[0] = fader;
            s
        };
        let merged = |fader, layers: &[Layer]| merge(&faders, &since(fader), &switch, layers)[0];

        // the newest of fader and layers wins, whatever the order and the level (not scaled, not the highest)
        assert_eq!(merged(at(0), &[Layer { values: a, level: 1, since: at(1) }, Layer { values: b, level: 255, since: at(2) }]), 20);
        assert_eq!(merged(at(0), &[Layer { values: b, level: 255, since: at(2) }, Layer { values: a, level: 1, since: at(3) }]), 10);
        assert_eq!(merged(at(5), &[Layer { values: a, level: 255, since: at(3) }]), 200); // fader moved later
        assert_eq!(merged(None, &[Layer { values: a, level: 255, since: at(0) }]), 10); // a fader never moved loses
        assert_eq!(merged(None, &[Layer { values: a, level: 255, since: None }]), 200); // not the current step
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
        assert!(live.edit_start(Some("red"), 1));
        assert_eq!(&live.faders[..3], &[0, 255, 9]); // scene channels loaded, others untouched
        assert!(!live.edit_start(Some("nope"), 1));
        live.set(1, 7); // edit
        assert!(live.edit_start(None, 1)); // starting again keeps the first backup
        assert!(!live.edit_end(2)); // another desk can't end it
        assert_eq!(live.faders[1], 7);
        assert!(live.edit_end(1));
        assert_eq!(&live.faders[..3], &[0, 0, 9]); // back to before editing
        assert!(!live.edit_end(1));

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

        assert!(live.record_chaser("chase", vec![], 1.0).is_err());
        assert!(live.record_chaser("chase", vec![step("nope", 0.0, 1.0, 0.0)], 1.0).is_err());
        assert!(live.record_chaser("chase", vec![step("red", -1.0, 1.0, 0.0)], 1.0).is_err());
        assert!(live.record_chaser("red", vec![step("blue", 0.0, 1.0, 0.0)], 1.0).is_err()); // a scene's name
        live.record_chaser(" chase ", vec![step("red", 0.0, 1.0, 0.0), step("blue", 0.0, 1.0, 0.0)], 1.0).unwrap();
        assert!(live.record("chase", &["A".into()]).is_err()); // and the other way round
        assert_eq!(live.functions[2].name(), "chase");

        assert!(live.set_level("chase", 255));
        let t0 = live.started["chase"].0;
        let at = |live: &Live, s: f64| live.output_at(t0 + std::time::Duration::from_secs_f64(s));
        assert_eq!(&at(&live, 0.5)[..4], &[0, 255, 0, 0]); // step 1: red
        assert_eq!(&at(&live, 1.5)[..4], &[0, 0, 0, 255]); // step 2: blue
        assert_eq!(&at(&live, 2.5)[..4], &[0, 255, 0, 0]); // looped

        live.set_level("chase", 128); // level scales, the run goes on
        assert_eq!(live.started["chase"].0, t0);
        assert_eq!(at(&live, 0.5)[1], 128);
        live.set_level("chase", 0);
        assert!(!live.started.contains_key("chase"));
        live.set_level("chase", 255);
        assert!(live.started["chase"].0 >= t0); // starts over

        assert!(live.delete("red")); // a step whose scene is gone is skipped
        assert_eq!(&at(&live, 0.5)[..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn speed_scales_the_times_and_a_new_speed_goes_on_without_a_jump() {
        let mut live = live();
        live.set(1, 255); // A Red
        live.record("a", &["A".into()]).unwrap();
        live.clear();
        live.set(3, 255); // B Red
        live.record("b", &["B".into()]).unwrap();
        live.clear();
        // a for 1 s, b for 2 s: a 3 s loop
        let steps = || vec![step("a", 0.0, 1.0, 0.0), step("b", 0.0, 2.0, 0.0)];
        assert!(live.record_chaser("chase", steps(), 0.0).is_err());

        live.record_chaser("chase", steps(), 2.0).unwrap();
        live.set_level("chase", 255);
        let t0 = live.started["chase"].0;
        let at = |live: &Live, s: f64| live.output_at(t0 + Duration::from_secs_f64(s));
        assert_eq!(&at(&live, 0.25)[..4], &[0, 255, 0, 0]); // a
        assert_eq!(&at(&live, 0.75)[..4], &[0, 0, 0, 255]); // already b: twice as fast

        // 1.5 s into the loop at 1x: b. At 2x without care that would be 3 s, the start again (a); it stays b
        live.record_chaser("chase", steps(), 1.0).unwrap();
        live.started.insert("chase".into(), (Instant::now() - Duration::from_millis(1500), 0));
        assert_eq!(&live.output()[..4], &[0, 0, 0, 255]);
        live.record_chaser("chase", steps(), 2.0).unwrap();
        assert_eq!(&live.output()[..4], &[0, 0, 0, 255]);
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
        // dimmers from faders and functions alike; the colour stays, the fixture's dimmer already halves it
        assert_eq!(&live.output()[..3], &[100, 255, 50]);
        live.blackout = true;
        assert_eq!(live.output(), [0; UNIVERSE]); // colours too, so nothing glows
        live.blackout = false; // the same look comes back
        assert_eq!(&live.output()[..3], &[100, 255, 50]);
        assert_eq!(live.faders[2], 100); // neither touched the faders

        // a fixture without a dimmer is dimmed through its colours
        let red = ChannelKind::Color { color: "#ff0000".into() };
        let rgb = Fixture { name: "RGB".into(), model: "m".into(), address: 1, channels: vec![channel("Red", red)] };
        let mut live = Live::new(vec![rgb], vec![]);
        live.set(0, 200);
        live.master = 128;
        assert_eq!(live.output()[0], 100);
    }

    #[test]
    fn rename_takes_every_reference_along() {
        let mut live = live();
        live.set(1, 255);
        live.record("red", &["A".into()]).unwrap();
        live.record("blue", &["B".into()]).unwrap();
        live.clear();
        live.record_chaser("chase", vec![step("red", 0.0, 1.0, 0.0), step("blue", 0.0, 1.0, 0.0)], 1.0).unwrap();
        let at = discopult_protocol::Cell { x: 0, y: 0 };
        live.panel.widgets = vec![
            Widget::Button { at, label: String::new(), function: "red".into(), flash: false, color: String::new() },
            Widget::Solo {
                at: discopult_protocol::Cell { y: 1, ..at },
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
        assert!(matches!(&live.panel.widgets[0], Widget::Button { function, .. } if function == "warm red"));
        assert!(matches!(&live.panel.widgets[1], Widget::Solo { buttons, .. } if buttons[0].function == "warm red"));
        assert_eq!(live.levels.get("warm red"), Some(&200));
        assert!(!live.levels.contains_key("red"));
        assert!(live.started.contains_key("warm red"));
        assert_eq!(live.output()[1], 200); // still playing under its new name
        live.rename("warm red", "warm red").unwrap(); // unchanged name is fine
    }

    #[test]
    fn switch_channels_snap_skip_master_and_clear_to_home() {
        // ch 0 Dimmer (brightness), ch 1 Strobe (switch, home 5)
        let strobe = Channel { home: 5, ..channel("Strobe", ChannelKind::Strobe) };
        let par = Fixture { name: "P".into(), model: "m".into(), address: 1, channels: vec![channel("Dimmer", ChannelKind::Intensity), strobe] };
        let mut live = Live::new(vec![par], vec![]);
        assert_eq!(live.faders[1], 5); // starts at home

        live.set(0, 255);
        live.set(1, 100);
        live.record("fast", &["P".into()]).unwrap();
        live.set(1, 0);
        live.record("open", &["P".into()]).unwrap();
        live.set(0, 0);

        live.set_level("fast", 128);
        let t0 = live.started["fast"].0;
        let out = live.output_at(t0);
        assert_eq!(&out[..2], &[128, 100]); // dimmer scaled by level, strobe not

        live.set(1, 30); // moving the fader later wins
        assert_eq!(live.output()[1], 30);
        live.set_level("open", 255); // starting a scene later wins again
        assert_eq!(live.output()[1], 0);

        live.master = 128; // master dims brightness only
        assert_eq!(&live.output()[..2], &[128, 0]);
        live.blackout = true;
        assert_eq!(&live.output()[..2], &[0, 0]);
        live.blackout = false;
        live.master = 255;

        // a chaser: the strobe snaps to the current step's value as soon as the step begins, even while it fades in
        live.set_level("fast", 0);
        live.set_level("open", 0);
        live.record_chaser("chase", vec![step("fast", 0.5, 0.5, 0.0), step("open", 0.5, 0.5, 0.0)], 1.0).unwrap();
        live.set_level("chase", 255);
        let t0 = live.started["chase"].0;
        let at = |live: &Live, s: f64| live.output_at(t0 + Duration::from_secs_f64(s));
        assert_eq!(at(&live, 0.1)[1], 100); // step 1 fading in: strobe already there
        assert_eq!(at(&live, 1.1)[1], 0); // step 2 began at 1.0
        assert_eq!(at(&live, 2.2)[1], 100); // looped

        live.clear(); // home values, and as the latest change
        assert_eq!(live.faders[1], 5);
        assert_eq!(live.output()[1], 5);
    }

    fn pattern(n: usize, lit: u16, fade: f64, direction: Direction) -> Pattern {
        let color = |c: &str| discopult_protocol::PatternColor { mix: [(c.into(), 255)].into() };
        Pattern {
            fixtures: (0..n).map(|i| format!("F{i}")).collect(),
            colors: vec![color("Red"), color("Blue")],
            lit,
            fade_in: fade,
            hold: 1.0 - fade,
            wait: 0.0,
            fade_out: fade,
            direction,
            speed: 1.0,
            background: None,
        }
    }

    /// A pattern's spots `t` seconds in, always with the same seed.
    fn spots(p: &Pattern, t: f64) -> Vec<(usize, usize, f64)> {
        pattern_spots(p, t, 0)
    }

    /// The lit (fixture, colour) pairs at full `t` seconds in.
    fn lit_at(p: &Pattern, t: f64) -> Vec<(usize, usize)> {
        spots(p, t).into_iter().filter(|s| s.2 == 1.0).map(|(i, c, _)| (i, c)).collect()
    }

    #[test]
    fn pattern_chases_in_every_direction_with_a_colour_per_lap() {
        let p = pattern(3, 1, 0.0, Direction::Forward);
        let run: Vec<_> = (0..7).map(|t| lit_at(&p, t as f64 + 0.5)).collect();
        assert_eq!(run, [[(0, 0)], [(1, 0)], [(2, 0)], [(0, 1)], [(1, 1)], [(2, 1)], [(0, 0)]]); // red lap, blue lap, again

        let p = pattern(3, 1, 0.0, Direction::Backward);
        assert_eq!(lit_at(&p, 0.5), [(2, 0)]);
        assert_eq!(lit_at(&p, 2.5), [(0, 0)]);

        // bounce: 0 1 2 1, then the next colour; the block stays inside the row
        let p = pattern(3, 1, 0.0, Direction::Bounce);
        let run: Vec<_> = (0..5).map(|t| lit_at(&p, t as f64 + 0.5)).collect();
        assert_eq!(run, [[(0, 0)], [(1, 0)], [(2, 0)], [(1, 0)], [(0, 1)]]);
        let p = pattern(4, 2, 0.0, Direction::Bounce);
        let run: Vec<_> = (0..5).map(|t| lit_at(&p, t as f64 + 0.5)).collect();
        assert_eq!(run, [[(0, 0), (1, 0)], [(1, 0), (2, 0)], [(2, 0), (3, 0)], [(1, 0), (2, 0)], [(0, 1), (1, 1)]]);

        // forward with a wider block wraps around the end
        let p = pattern(3, 2, 0.0, Direction::Forward);
        assert_eq!(lit_at(&p, 2.5), [(0, 0), (2, 0)]);

        // random: every fixture once per lap in the lap's colour, and not the same order every lap
        let p = pattern(6, 1, 0.0, Direction::Random);
        let laps: Vec<Vec<(usize, usize)>> =
            (0..50).map(|lap| (0..6).map(|k| lit_at(&p, (lap * 6 + k) as f64 + 0.5)[0]).collect()).collect();
        for (lap, run) in laps.iter().enumerate() {
            let mut fixtures: Vec<usize> = run.iter().map(|&(i, _)| i).collect();
            fixtures.sort();
            assert_eq!(fixtures, [0, 1, 2, 3, 4, 5]);
            assert!(run.iter().all(|&(_, c)| c == lap % 2));
        }
        assert!(laps.windows(2).all(|w| w[0].iter().map(|s| s.0).ne(w[1].iter().map(|s| s.0))));
        assert!(laps.windows(2).all(|w| w[0][5].0 != w[1][0].0)); // a lap never starts where the last one ended
        // another start, another seed: another order
        let first_lap = |seed| (0..6).map(|k| pattern_spots(&p, k as f64 + 0.5, seed)[0].0).collect::<Vec<_>>();
        assert!((1..5).any(|seed| first_lap(seed) != first_lap(0)));
    }

    #[test]
    fn pattern_waits_between_positions() {
        // 4 lamps: each fades in 1 s, holds 1 s, fades out 1 s; the next starts 11 s after the fade out began, so
        // after 10 s with nothing lit
        let p = Pattern { fade_in: 1.0, hold: 1.0, fade_out: 1.0, wait: 11.0, ..pattern(4, 1, 0.0, Direction::Forward) };
        assert_eq!(spots(&p, 0.5), [(0, 0, 0.5)]); // F0 coming up
        assert_eq!(spots(&p, 1.5), [(0, 0, 1.0)]); // holding
        assert_eq!(spots(&p, 2.5), [(0, 0, 0.5)]); // going down
        assert!(spots(&p, 3.5).is_empty()); // the pause
        assert!(spots(&p, 12.9).is_empty());
        assert_eq!(spots(&p, 13.5), [(1, 0, 0.5)]); // F1 comes up

        // wait = fade out: one right after the other, no pause and no overlap
        let p = Pattern { wait: 1.0, ..p };
        assert_eq!(spots(&p, 2.5), [(0, 0, 0.5)]);
        assert_eq!(spots(&p, 3.5), [(1, 0, 0.5)]);
    }

    #[test]
    fn pattern_moves_with_a_crossover_then_holds() {
        // 5 fixtures, 1 s per position: fade in and out 0.5 s, then hold 0.5 s
        let p = pattern(5, 1, 0.5, Direction::Forward);
        assert_eq!(spots(&p, 0.75), [(0, 0, 1.0)]); // F0 holds
        assert_eq!(spots(&p, 1.25), [(0, 0, 0.5), (1, 0, 0.5)]); // F0 goes while F1 comes, at the same time
        assert_eq!(spots(&p, 1.75), [(1, 0, 1.0)]); // F1 holds

        // a comet: hard front, a tail over two positions
        let comet = Pattern { fade_out: 2.0, ..pattern(5, 1, 0.0, Direction::Forward) };
        assert_eq!(spots(&comet, 2.5), [(0, 0, 0.25), (1, 0, 0.75), (2, 0, 1.0)]);
        // the tail runs on across the loop end (blue F4 into red F0), but not into the first loop
        assert_eq!(spots(&comet, 0.5), [(0, 0, 1.0)]);
        assert!(spots(&comet, 10.5).contains(&(4, 1, 0.75)));

        // F1 is in two positions in a row: going out of one and into the next adds up, it stays full
        let p = pattern(3, 2, 0.5, Direction::Forward);
        assert!(spots(&p, 1.25).contains(&(1, 0, 1.0)));
        assert!(spots(&pattern(0, 1, 0.0, Direction::Forward), 1.0).is_empty()); // nothing to run: dark
    }

    #[test]
    fn pattern_records_checks_and_plays_colours_by_channel_name() {
        // A: Dimmer, Red (ch 0-1); B: Dimmer, Red (ch 2-3); a strobe-only fixture would be left alone
        let mut live = live();
        let mut p = pattern(2, 1, 0.0, Direction::Forward);
        p.fixtures = vec!["A".into(), "B".into()];
        p.colors[0].mix.insert("UV".into(), 255); // a colour the fixtures don't have: ignored

        assert!(live.record_pattern(" ", p.clone()).is_err());
        assert!(live.record_pattern("run", Pattern { fixtures: vec!["nope".into()], ..p.clone() }).is_err());
        assert!(live.record_pattern("run", Pattern { lit: 3, ..p.clone() }).is_err());
        assert!(live.record_pattern("run", Pattern { hold: 0.0, ..p.clone() }).is_err()); // never stays anywhere
        assert!(live.record_pattern("run", Pattern { colors: vec![], ..p.clone() }).is_err());
        live.record_pattern(" run ", p).unwrap();
        assert_eq!(live.functions[0].kind(), "Pattern");

        live.set_level("run", 255);
        let t0 = live.started["run"].0;
        let at = |live: &Live, s: f64| live.output_at(t0 + Duration::from_secs_f64(s));
        assert_eq!(&at(&live, 0.5)[..4], &[255, 255, 0, 0]); // A red: dimmer full, red from the mix
        assert_eq!(&at(&live, 1.5)[..4], &[0, 0, 255, 255]); // B
        assert_eq!(&at(&live, 2.5)[..4], &[255, 0, 0, 0]); // blue lap: these fixtures have no Blue, dimmer only
        live.set_level("run", 128);
        assert_eq!(&at(&live, 0.5)[..2], &[128, 128]); // the level scales it

        live.rename("run", "chase").unwrap();
        assert_eq!(live.functions[0].name(), "chase");
    }

    #[test]
    fn pattern_background_fills_the_rest_and_blends_while_fading() {
        // A: Dimmer, Red (ch 0-1); B: Dimmer, Red (ch 2-3). Colour: Red 255 over a background of Red 55
        let mut live = live();
        let mut p = pattern(2, 1, 0.5, Direction::Forward);
        p.fixtures = vec!["A".into(), "B".into()];
        p.background = Some(discopult_protocol::PatternColor { mix: [("Red".into(), 55)].into() });
        live.record_pattern("run", p).unwrap();
        live.set_level("run", 255);
        let t0 = live.started["run"].0;
        let at = |live: &Live, s: f64| live.output_at(t0 + Duration::from_secs_f64(s));

        assert_eq!(&at(&live, 0.75)[..4], &[255, 255, 255, 55]); // A holds the colour, B the background (dimmer full)
        assert_eq!(&at(&live, 1.25)[..4], &[255, 155, 255, 155]); // crossing over: both half way between the two
        live.set_level("run", 0);
        assert_eq!(&at(&live, 0.75)[..4], &[0, 0, 0, 0]); // off: the background goes too
    }

    #[test]
    fn current_step_and_when_it_began() {
        let steps = [step("a", 0.5, 0.5, 2.0), step("b", 0.0, 2.0, 0.0)];
        assert_eq!(current_step(&steps, 0.2), Some((0, 0.0)));
        assert_eq!(current_step(&steps, 1.5), Some((1, 1.0)));
        assert_eq!(current_step(&steps, 3.2), Some((0, 3.0))); // second loop
        assert_eq!(current_step(&[step("a", 0.0, 0.0, 1.0)], 1.0), None);
    }
}

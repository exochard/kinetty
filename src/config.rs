//! Settings: built-in defaults, then the user's config file, then a named
//! profile, then command-line overrides. Every layer is plain TOML data; a
//! theme holds colours only and cannot launch anything.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;

use serde::Deserialize;
use toml::Value;

use crate::actions::{ACTIONS, ActionId};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Controls {
    OnInput,
    Always,
    Hidden,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Glyphs {
    Unicode,
    Ascii,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TimeFormat {
    ElapsedTotal,
    ElapsedRemaining,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Ui {
    pub controls: Controls,
    /// Seconds without input before controls hide during playback.
    pub hide_after: f64,
    pub timeline: bool,
    pub glyphs: Glyphs,
    pub time: TimeFormat,
    pub mouse: bool,
    pub thumbnails: bool,
    pub full_terminal: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Ui {
            controls: Controls::OnInput,
            hide_after: 2.5,
            timeline: true,
            glyphs: Glyphs::Unicode,
            time: TimeFormat::ElapsedTotal,
            mouse: true,
            thumbnails: true,
            full_terminal: false,
        }
    }
}

/// A colour role: the terminal's own colour, or an explicit RGB value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    Terminal,
    Rgb(u8, u8, u8),
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        parse_color(&s).ok_or_else(|| serde::de::Error::custom(format!("{s:?} is not \"terminal\" or #rrggbb")))
    }
}

pub fn parse_color(s: &str) -> Option<Color> {
    if s == "terminal" {
        return Some(Color::Terminal);
    }
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some(Color::Rgb(byte(0)?, byte(2)?, byte(4)?))
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    /// Name of a file in the themes directory whose colours apply first.
    pub name: Option<String>,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub panel: Color,
    pub background: Color,
    /// Something needs attention: waiting for data, a doubtful value.
    pub warning: Color,
    pub danger: Color,
}

/// The colours a frame is drawn with, all of them definite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub text: Rgb,
    pub muted: Rgb,
    pub accent: Rgb,
    pub panel: Rgb,
    /// The panel is the terminal's own background, which needs no paint where
    /// no picture lies under it.
    pub own: bool,
    /// The row under the cursor.
    pub row: Rgb,
    pub warning: Rgb,
    pub danger: Rgb,
}

pub type Rgb = [u8; 3];

/// `part` in `whole` parts of `a`, the rest `b`.
pub fn mix(a: Rgb, b: Rgb, part: u16, whole: u16) -> Rgb {
    let blend = |i: usize| ((u16::from(a[i]) * part + u16::from(b[i]) * (whole - part)) / whole) as u8;
    [blend(0), blend(1), blend(2)]
}

pub fn is_light(colour: Rgb) -> bool {
    luma(colour) > 127
}

fn luma([r, g, b]: Rgb) -> u32 {
    (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000
}

/// The light each value of a channel gives, from 0 to 1.
static LIGHT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|v| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    })
});

fn weigh([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// How bright a colour is, as linear light from 0 to 1.
pub fn light(colour: Rgb) -> f32 {
    weigh(colour.map(|v| LIGHT[usize::from(v)]))
}

/// This colour, made at least so bright. It keeps its hue as far as it can and
/// takes in white for the rest.
pub fn raise(colour: Rgb, least: f32) -> Rgb {
    let have = light(colour);
    if have >= least {
        return colour;
    }
    let most = colour.map(|v| LIGHT[usize::from(v)]).into_iter().fold(0.001, f32::max);
    let up = (least / have.max(0.001)).min(1.0 / most);
    let full = colour.map(|v| LIGHT[usize::from(v)] * up);
    let have = weigh(full);
    let white = ((least - have) / (1.0 - have)).max(0.0);
    full.map(|v| {
        let v = v + (1.0 - v) * white;
        let v = if v <= 0.00304 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (v * 255.0).ceil().min(255.0) as u8
    })
}

/// WCAG contrast, from 1 to 21.
fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (light(a) + 0.05, light(b) + 0.05);
    if a > b { a / b } else { b / a }
}

/// Quieter than `text`, as far as that can still be read under the cursor
/// too. A terminal with soft colours has less to give away.
fn quiet(text: Rgb, panel: Rgb, row: Rgb) -> Rgb {
    let steps = (20..=30).map(|part| mix(text, panel, part, 30));
    steps
        .into_iter()
        .find(|c| contrast(*c, panel).min(contrast(*c, row)) >= 3.0)
        .unwrap_or(text)
}

impl Theme {
    /// Fill in what the theme leaves to the terminal. `ink` and `paper` are
    /// the terminal's own text and background, when it told them. A panel is
    /// always a shade off the background: the picture shows through cells
    /// that have the terminal's own.
    pub fn palette(&self, ink: Option<Rgb>, paper: Option<Rgb>) -> Palette {
        let (ink, paper) = ink.zip(paper).unwrap_or(([0xd8; 3], [0x12; 3]));
        let or = |c: Color, own: Rgb| match c {
            Color::Rgb(r, g, b) => [r, g, b],
            Color::Terminal => own,
        };
        // The picture shows through cells of exactly the terminal's colour.
        let beside = |[r, g, b]: Rgb| [r, g, if b < 128 { b + 1 } else { b - 1 }];
        let panel = or(self.panel, beside(paper));
        let light = is_light(panel);
        let pick = |on_light: Rgb, on_dark: Rgb| if light { on_light } else { on_dark };
        // A theme that sets only its panel can clash with the terminal's text.
        let readable = luma(ink).abs_diff(luma(panel)) > 90;
        let text = or(self.text, if readable { ink } else { pick([0x1c; 3], [0xe4; 3]) });
        let accent = or(self.accent, pick([0x59, 0x3d, 0xc2], [0xb9, 0xa7, 0xf5]));
        let row = mix(accent, panel, 1, 9);
        Palette {
            text,
            muted: or(self.muted, quiet(text, panel, row)),
            accent,
            panel,
            own: self.panel == Color::Terminal,
            row,
            warning: or(self.warning, pick([0x87, 0x5f, 0x00], [0xd7, 0xaf, 0x5f])),
            danger: or(self.danger, pick([0xaf, 0x1f, 0x1f], [0xe8, 0x8a, 0x80])),
        }
    }
}

pub static THEMES: std::sync::LazyLock<BTreeMap<String, toml::Table>> =
    std::sync::LazyLock::new(|| toml::from_str(include_str!("themes.toml")).expect("bundled theme data"));

impl Default for Theme {
    fn default() -> Self {
        Theme {
            name: None,
            text: Color::Terminal,
            muted: Color::Terminal,
            accent: Color::Terminal,
            panel: Color::Terminal,
            background: Color::Terminal,
            warning: Color::Terminal,
            danger: Color::Terminal,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Playback {
    pub seek: f64,
    pub seek_long: f64,
    pub volume_step: f64,
    pub speed_step: f64,
    pub sub_delay_step: f64,
    pub audio_lang: String,
    pub sub_lang: String,
    /// Kinds of skip range (for example "opening") skipped without asking.
    pub auto_skip: Vec<String>,
    pub volume: Option<f64>,
}

impl Default for Playback {
    fn default() -> Self {
        Playback {
            seek: 5.0,
            seek_long: 60.0,
            volume_step: 5.0,
            speed_step: 0.1,
            sub_delay_step: 0.1,
            audio_lang: String::new(),
            sub_lang: String::new(),
            auto_skip: Vec::new(),
            volume: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Subtitles {
    pub scale: f64,
    pub font: String,
    pub border: Option<f64>,
    /// Vertical position, 0 top to 100 bottom.
    pub position: Option<f64>,
    /// Keep the styling authored in ASS files.
    pub keep_ass_style: bool,
}

impl Default for Subtitles {
    fn default() -> Self {
        Subtitles {
            scale: 1.0,
            font: String::new(),
            border: None,
            position: None,
            keep_ass_style: true,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Engine {
    /// Extra mpv options, for example hwdec or a video filter.
    pub options: BTreeMap<String, String>,
    /// Contrast-adaptive sharpening strength, 0 to 1, applied only when frames
    /// are scaled in software; off when unset.
    pub sharpen: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct File {
    profile: Option<String>,
    ui: Option<Value>,
    theme: Option<Value>,
    playback: Option<Value>,
    subtitles: Option<Value>,
    engine: Option<Value>,
    keys: Option<Value>,
    aliases: Option<Value>,
    profiles: Option<Value>,
}

/// Fully resolved settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub ui: Ui,
    pub theme: Theme,
    pub playback: Playback,
    pub subtitles: Subtitles,
    pub engine: Engine,
    pub keys: Keymap,
    pub aliases: crate::command::Aliases,
    pub profile: Option<String>,
    /// All that can be chosen.
    pub profiles: Vec<String>,
    /// Dotted key -> layer that set it, for diagnostics.
    pub origins: BTreeMap<String, String>,
    /// A theme the settings name and no file defines.
    pub missing_theme: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            ui: Ui::default(),
            theme: Theme::default(),
            playback: Playback::default(),
            subtitles: Subtitles::default(),
            engine: Engine::default(),
            keys: Keymap::defaults(),
            aliases: Default::default(),
            profile: None,
            profiles: Vec::new(),
            origins: BTreeMap::new(),
            missing_theme: None,
        }
    }
}

/// Key name -> action, for the playback context.
#[derive(Clone, Debug, PartialEq)]
pub struct Keymap {
    map: HashMap<String, ActionId>,
}

impl Keymap {
    pub fn defaults() -> Self {
        let mut map = HashMap::new();
        for s in ACTIONS {
            for k in s.keys {
                map.insert((*k).to_string(), s.id);
            }
        }
        Keymap { map }
    }

    pub fn get(&self, key: &str) -> Option<ActionId> {
        self.map.get(key).copied()
    }

    /// Keys bound to an action, sorted for stable help text.
    pub fn keys_for(&self, id: ActionId) -> Vec<String> {
        let mut keys: Vec<String> = self
            .map
            .iter()
            .filter(|(_, v)| **v == id)
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort_by_key(|k| (k.len() > 1, k.clone()));
        keys
    }

    fn apply(&mut self, table: &toml::Table) -> Result<(), String> {
        for (key, v) in table {
            let name = v
                .as_str()
                .ok_or_else(|| format!("keys.playback.{key}: expected an action name"))?;
            if !valid_key_name(key) {
                return Err(format!("keys.playback: {key:?} is not a key name"));
            }
            if name.is_empty() || name == "none" {
                self.map.remove(key);
                continue;
            }
            let id =
                ActionId::from_name(name).ok_or_else(|| format!("keys.playback.{key}: unknown action {name:?}"))?;
            self.map.insert(key.clone(), id);
        }
        Ok(())
    }

    /// Quit must stay reachable, or a remap could trap the viewer.
    fn check(&self) -> Result<(), String> {
        if self.keys_for(ActionId::Quit).is_empty() {
            return Err("keys: no key is left for quit".into());
        }
        Ok(())
    }
}

const NAMED_KEYS: &[&str] = &[
    "space",
    "tab",
    "backtab",
    "esc",
    "enter",
    "backspace",
    "left",
    "right",
    "up",
    "down",
    "home",
    "end",
    "pageup",
    "pagedown",
    "delete",
    "insert",
];

fn valid_key_name(key: &str) -> bool {
    let mut base = key;
    for modifier in ["meta-", "hyper-", "super-", "ctrl-", "alt-", "shift-"] {
        base = base.strip_prefix(modifier).unwrap_or(base);
    }
    base.chars().count() == 1
        || NAMED_KEYS.contains(&base)
        || (base.starts_with('f') && base[1..].parse::<u8>().is_ok())
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/nonexistent"))
        .join("kinetty")
}

pub struct Layer {
    pub origin: String,
    pub table: toml::Table,
}

impl Layer {
    pub fn parse(origin: &str, text: &str) -> Result<Self, String> {
        let table: toml::Table = text.parse().map_err(|e: toml::de::Error| {
            let place = e
                .span()
                .map(|s| {
                    let line = text[..s.start.min(text.len())].matches('\n').count() + 1;
                    format!(" (line {line})")
                })
                .unwrap_or_default();
            format!("{origin}{place}: {}", e.message())
        })?;
        Ok(Layer {
            origin: origin.to_string(),
            table,
        })
    }

    /// `--set ui.glyphs=ascii` style overrides.
    pub fn from_overrides(items: &[String]) -> Result<Self, String> {
        let mut table = toml::Table::new();
        for item in items {
            let (key, raw) = item
                .split_once('=')
                .ok_or_else(|| format!("--set {item}: expected key=value"))?;
            let path: Vec<&str> = key.split('.').collect();
            if path.len() < 2 || path.iter().any(|p| p.is_empty()) {
                return Err(format!("--set {item}: expected section.key=value"));
            }
            // A TOML literal when it parses as one, otherwise a string.
            let value = format!("v = {raw}")
                .parse::<toml::Table>()
                .ok()
                .and_then(|mut t| t.remove("v"))
                .unwrap_or_else(|| Value::String(raw.to_string()));
            let mut leaf = value;
            for part in path.iter().rev() {
                let mut t = toml::Table::new();
                t.insert((*part).to_string(), leaf);
                leaf = Value::Table(t);
            }
            if let Value::Table(t) = leaf {
                merge(&mut table, t);
            }
        }
        Ok(Layer {
            origin: "command line".into(),
            table,
        })
    }
}

fn merge(base: &mut toml::Table, over: toml::Table) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(Value::Table(b)), Value::Table(o)) => merge(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

fn record_origins(prefix: &str, table: &toml::Table, origin: &str, out: &mut BTreeMap<String, String>) {
    for (k, v) in table {
        let key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            Value::Table(t) if !matches!(k.as_str(), "options") => record_origins(&key, t, origin, out),
            _ => {
                out.insert(key, origin.to_string());
            }
        }
    }
}

fn section<T: for<'de> Deserialize<'de>>(table: &toml::Table, name: &str) -> Result<T, String> {
    let v = table.get(name).cloned().unwrap_or(Value::Table(toml::Table::new()));
    v.try_into()
        .map_err(|e: toml::de::Error| format!("[{name}] {}", e.message()))
}

/// Resolve settings from layers, lowest precedence first. `profile` from the
/// command line wins over the one named in the file.
pub fn resolve(layers: &[Layer], profile: Option<&str>, themes: &Path) -> Result<Settings, String> {
    let mut merged = toml::Table::new();
    let mut origins = BTreeMap::new();
    let mut profiles = toml::Table::new();
    let mut chosen = profile.map(str::to_string);
    for layer in layers {
        let mut t = layer.table.clone();
        // Validate top-level keys early so a typo names its layer.
        let _: File = Value::Table(t.clone())
            .try_into()
            .map_err(|e: toml::de::Error| format!("{}: {}", layer.origin, e.message()))?;
        // Earlier sample files set it; nothing in the player moves.
        let still = |t: &mut toml::Table| {
            if let Some(Value::Table(ui)) = t.get_mut("ui") {
                ui.remove("reduced_motion");
            }
        };
        still(&mut t);
        if let Some(Value::Table(named)) = t.get_mut("profiles") {
            named.iter_mut().filter_map(|(_, p)| p.as_table_mut()).for_each(still);
        }
        if let Some(Value::Table(p)) = t.remove("profiles") {
            merge(&mut profiles, p);
        }
        if let Some(Value::String(p)) = t.remove("profile")
            && profile.is_none()
        {
            chosen = Some(p);
        }
        record_origins("", &t, &layer.origin, &mut origins);
        merge(&mut merged, t);
    }
    if let Some(name) = &chosen {
        let Some(Value::Table(p)) = profiles.get(name) else {
            return Err(format!("profile {name:?} is not defined"));
        };
        record_origins("", p, &format!("profile {name}"), &mut origins);
        // Command-line values must still win over the profile.
        let cli: Vec<&Layer> = layers.iter().filter(|l| l.origin == "command line").collect();
        merge(&mut merged, p.clone());
        for l in cli {
            let mut t = l.table.clone();
            t.remove("profiles");
            t.remove("profile");
            record_origins("", &t, &l.origin, &mut origins);
            merge(&mut merged, t);
        }
    }

    // A named theme file applies under any colours set inline.
    let mut missing_theme = None;
    if let Some(Value::Table(theme)) = merged.get("theme").cloned()
        && let Some(Value::String(name)) = theme.get("name")
    {
        if name.contains('/') || name.starts_with('.') {
            return Err(format!("theme name {name:?} must be a plain file name"));
        }
        let path = themes.join(format!("{name}.toml"));
        let mut colours = match std::fs::read_to_string(&path) {
            Ok(text) => {
                let file = Layer::parse(&path.display().to_string(), &text)?;
                match file.table.get("theme") {
                    Some(Value::Table(t)) => t.clone(),
                    _ => file.table,
                }
            }
            // The palette the player starts with, over one named elsewhere.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && name == "default" => toml::Table::new(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match THEMES.get(name) {
                Some(theme) => theme.clone(),
                None if origins.get("theme.name").is_some_and(|by| by == "command line") => {
                    return Err(format!("unknown theme {name:?}"));
                }
                // A theme file somebody deleted is no reason not to play.
                None => {
                    missing_theme = Some(name.clone());
                    toml::Table::new()
                }
            },
            Err(e) => return Err(format!("theme {}: {e}", path.display())),
        };
        let _: Theme = Value::Table(colours.clone())
            .try_into()
            .map_err(|e: toml::de::Error| format!("{}: {}", path.display(), e.message()))?;
        merge(&mut colours, theme);
        merged.insert("theme".into(), Value::Table(colours));
    }

    let mut keys = Keymap::defaults();
    if let Some(Value::Table(k)) = merged.get("keys") {
        for (context, table) in k {
            let Value::Table(table) = table else {
                return Err(format!("keys.{context}: expected a table"));
            };
            match context.as_str() {
                "playback" => keys.apply(table)?,
                other => return Err(format!("keys.{other}: unknown context (use keys.playback)")),
            }
        }
    }
    keys.check()?;

    let settings = Settings {
        ui: section(&merged, "ui")?,
        theme: section(&merged, "theme")?,
        playback: section(&merged, "playback")?,
        subtitles: section(&merged, "subtitles")?,
        engine: section(&merged, "engine")?,
        keys,
        aliases: section(&merged, "aliases")?,
        profile: chosen,
        profiles: profiles.keys().cloned().collect(),
        origins,
        missing_theme,
    };
    validate(&settings)?;
    Ok(settings)
}

fn validate(s: &Settings) -> Result<(), String> {
    crate::command::validate_aliases(&s.aliases)?;
    let positive = [
        ("playback.seek", s.playback.seek),
        ("playback.seek_long", s.playback.seek_long),
        ("playback.volume_step", s.playback.volume_step),
        ("playback.speed_step", s.playback.speed_step),
        ("playback.sub_delay_step", s.playback.sub_delay_step),
        ("subtitles.scale", s.subtitles.scale),
    ];
    for (k, v) in positive {
        if !(v.is_finite() && v > 0.0) {
            return Err(format!("{k} must be a positive number"));
        }
    }
    if !(s.ui.hide_after.is_finite() && s.ui.hide_after >= 0.0) {
        return Err("ui.hide_after must be zero or more seconds".into());
    }
    if let Some(v) = s.engine.sharpen
        && !(0.0..=1.0).contains(&v)
    {
        return Err("engine.sharpen must be between 0 and 1".into());
    }
    for name in s.engine.options.keys() {
        if let Some(why) = engine_option_conflict(name) {
            return Err(format!("engine.options.{name}: {why}"));
        }
    }
    Ok(())
}

/// mpv options the player itself owns. Setting them would take the screen,
/// input or scripting away from it.
pub fn engine_option_conflict(name: &str) -> Option<&'static str> {
    let owned = [
        "vo",
        "config",
        "config-dir",
        "include",
        "use-filedir-conf",
        "reset-on-next-file",
        // Files beside a film are read as nothing but captions and sound.
        "sub-demuxer",
        "audio-demuxer",
        "script",
        "scripts",
        "osc",
        "terminal",
        "idle",
        "wid",
        "o",
        "input-ipc-server",
        "input-conf",
        "really-quiet",
        "msg-level",
        "player-operation-mode",
        "force-window",
        // It would open the next item before the player has seen it.
        "prefetch-playlist",
        // Without that thread a server that stops answering stops the player.
        "demuxer-thread",
    ];
    // mpv takes a list with what to do to it in the name, and a flag with a no.
    const LISTS: [&str; 8] = ["add", "append", "clr", "del", "pre", "remove", "set", "toggle"];
    let name = name.strip_prefix("no-").unwrap_or(name);
    let list = name.rsplit_once('-').filter(|(_, how)| LISTS.contains(how));
    let whole = [Some(name), list.map(|(list, _)| list)];
    let families = ["input-", "vo-", "load-", "osd-"];
    if whole.iter().flatten().any(|name| owned.contains(name)) || families.iter().any(|family| name.starts_with(family))
    {
        Some("is owned by the player")
    } else {
        None
    }
}

fn file_path(file: Option<&Path>) -> PathBuf {
    file.map(Path::to_path_buf)
        .unwrap_or_else(|| config_dir().join("config.toml"))
}

/// The file form of a setting the player saves; `None` means the default, which
/// the file leaves out.
pub fn saved(s: &Settings, key: &str) -> Option<toml_edit::Value> {
    let text = |t: &str| (!t.is_empty()).then(|| t.into());
    match key {
        "theme.name" => s.theme.name.as_deref().map(Into::into),
        "ui.glyphs" => Some(
            match s.ui.glyphs {
                Glyphs::Unicode => "unicode",
                Glyphs::Ascii => "ascii",
            }
            .into(),
        ),
        "ui.controls" => Some(
            match s.ui.controls {
                Controls::OnInput => "on-input",
                Controls::Always => "always",
                Controls::Hidden => "hidden",
            }
            .into(),
        ),
        "ui.thumbnails" => Some(s.ui.thumbnails.into()),
        "ui.full_terminal" => Some(s.ui.full_terminal.into()),
        "subtitles.scale" => Some(s.subtitles.scale.into()),
        "subtitles.position" => s.subtitles.position.map(Into::into),
        "subtitles.keep_ass_style" => Some(s.subtitles.keep_ass_style.into()),
        "playback.audio_lang" => text(&s.playback.audio_lang),
        "playback.sub_lang" => text(&s.playback.sub_lang),
        "playback.auto_skip" => Some(
            s.playback
                .auto_skip
                .iter()
                .map(String::as_str)
                .collect::<toml_edit::Array>()
                .into(),
        ),
        _ => unreachable!("{key} is not a saved setting"),
    }
}

/// Write one `section.key` into the settings file, or remove it for `None`,
/// keeping the rest of the file as the viewer wrote it. A missing file is
/// created; a symlink is followed to its target.
pub fn save(file: Option<&Path>, key: &str, value: Option<toml_edit::Value>) -> Result<(), String> {
    // Whoever saves the file in an editor meanwhile keeps what they wrote.
    while !save_once(file, key, value.clone(), || ())? {}
    Ok(())
}

/// False when somebody else changed the file after it was read. `between` runs
/// just before that is looked at.
fn save_once(
    file: Option<&Path>,
    key: &str,
    value: Option<toml_edit::Value>,
    between: impl FnOnce(),
) -> Result<bool, String> {
    use std::os::unix::fs::PermissionsExt;

    let (section, name) = key.split_once('.').expect("a section.key setting");
    let path = file_path(file);
    let named = path.clone();
    let fail = |e: std::io::Error| format!("{}: {e}", named.display());
    let (path, text, mode) = match std::fs::canonicalize(&path) {
        Ok(real) => {
            let text = std::fs::read_to_string(&real).map_err(fail)?;
            let mode = std::fs::metadata(&real).map_err(fail)?.permissions().mode() & 0o777;
            if mode & 0o200 == 0 {
                return Err(format!("{} is read-only", path.display()));
            }
            (real, text, mode)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && path.is_symlink() => {
            return Err(format!("{} links to a missing file", path.display()));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir).map_err(fail)?;
            }
            // An mpv option may hold a password.
            (path.clone(), String::new(), 0o600)
        }
        Err(e) => return Err(fail(e)),
    };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
        let first = e.to_string().lines().next().unwrap_or_default().to_owned();
        format!("{}: {first}", path.display())
    })?;
    match (doc.get(section), &value) {
        (None, None) => return Ok(true),
        (None, Some(_)) => {
            // Comments after the last table stay above the new one.
            let mut table = toml_edit::Table::new();
            let tail = doc.trailing().as_str().unwrap_or_default().trim_end().to_owned();
            if !tail.is_empty() {
                table.decor_mut().set_prefix(format!("{tail}\n\n"));
                doc.set_trailing("");
            }
            doc.insert(section, toml_edit::Item::Table(table));
        }
        (Some(item), _) if item.is_table_like() => {}
        (Some(_), _) => return Err(format!("{}: {section} is not a table", path.display())),
    }
    let table = doc[section].as_table_like_mut().expect("checked above");
    match value {
        Some(mut value) => {
            // The old value's spacing and trailing comment stay with the new one.
            if let Some(old) = table.get(name).and_then(toml_edit::Item::as_value) {
                *value.decor_mut() = old.decor().clone();
            }
            table.insert(name, toml_edit::Item::Value(value));
        }
        None => {
            table.remove(name);
        }
    }
    // Asked as late as can be: the disk may take a while.
    let still = || {
        between();
        match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(text.is_empty()),
            // Somebody may have closed it to others, too.
            now => Ok(now? == text && std::fs::metadata(&path)?.permissions().mode() & 0o777 == mode),
        }
    };
    crate::session::write_file_if(&path, doc.to_string().as_bytes(), mode, still).map_err(fail)
}

/// What became of one [`Saver::set`]. Values it replaced on the way are not
/// heard of again.
#[derive(Debug, PartialEq)]
pub struct Written {
    pub key: &'static str,
    pub id: u64,
    pub error: Option<String>,
}

/// Writes settings away from the interface, which must not wait for a disk.
/// Of several values for one key only the newest is written.
pub struct Saver {
    tx: Option<Sender<Job>>,
    written: Arc<Mutex<Vec<Written>>>,
    sent: std::cell::Cell<u64>,
    thread: Option<JoinHandle<()>>,
}

enum Job {
    Set(&'static str, u64, Option<toml_edit::Value>),
    Done(Sender<()>),
}

impl Saver {
    /// `wake` runs after a failure, which [`Saver::written`] then tells of.
    pub fn spawn(
        mut write: impl FnMut(&str, Option<toml_edit::Value>) -> Result<(), String> + Send + 'static,
        wake: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let theirs = written.clone();
        let thread = std::thread::Builder::new().name("settings".into()).spawn(move || {
            while let Ok(first) = rx.recv() {
                let mut newest = BTreeMap::new();
                let mut waiting = Vec::new();
                for job in std::iter::once(first).chain(rx.try_iter()) {
                    match job {
                        Job::Set(key, id, value) => {
                            newest.insert(key, (id, value));
                        }
                        Job::Done(tx) => waiting.push(tx),
                    }
                }
                for (key, (id, value)) in newest {
                    let error = write(key, value).err();
                    let failed = error.is_some();
                    let done = Written { key, id, error };
                    theirs.lock().unwrap_or_else(|e| e.into_inner()).push(done);
                    if failed {
                        wake();
                    }
                }
                // Dropping what waits tells each that its values are written.
                drop(waiting);
            }
        })?;
        Ok(Saver {
            tx: Some(tx),
            written,
            sent: Default::default(),
            thread: Some(thread),
        })
    }

    pub fn set(&self, key: &'static str, value: Option<toml_edit::Value>) -> u64 {
        let id = self.sent.get() + 1;
        self.sent.set(id);
        if let Some(tx) = &self.tx {
            let _ = tx.send(Job::Set(key, id, value));
        }
        id
    }

    /// Wait until everything handed over is in the file or has failed.
    pub fn flush(&self) {
        let (tx, rx) = channel();
        if let Some(jobs) = &self.tx
            && jobs.send(Job::Done(tx)).is_ok()
        {
            let _ = rx.recv();
        }
    }

    /// What was written, or could not be, since the last call.
    pub fn written(&self) -> Vec<Written> {
        std::mem::take(&mut self.written.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Load the user's settings. A missing file means defaults.
pub fn load(profile: Option<&str>, overrides: &[String], file: Option<&Path>) -> Result<Settings, String> {
    let dir = config_dir();
    let path = file_path(file);
    let mut layers = Vec::new();
    match std::fs::read_to_string(&path) {
        Ok(text) => layers.push(Layer::parse(&path.display().to_string(), &text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && file.is_none() => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    if !overrides.is_empty() {
        layers.push(Layer::from_overrides(overrides)?);
    }
    resolve(&layers, profile, &dir.join("themes"))
}

/// A sample configuration generated from the defaults.
pub fn sample() -> String {
    let d = Settings::default();
    let hex = |c: Color| match c {
        Color::Terminal => "terminal".to_string(),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
    };
    let mut out = String::new();
    out.push_str("# kinetty settings. Every key is optional.\n");
    out.push_str("# profile = \"cinema\"\n\n[ui]\n");
    out.push_str(&format!(
        "controls = \"on-input\"   # on-input, always, hidden\nhide_after = {}\ntimeline = {}\nglyphs = \"unicode\"      # unicode, ascii\ntime = \"elapsed-total\"   # elapsed-total, elapsed-remaining\nmouse = {}\nthumbnails = {}\nfull_terminal = {}      # true crops the picture to fill the terminal\n\n",
        d.ui.hide_after, d.ui.timeline, d.ui.mouse, d.ui.thumbnails, d.ui.full_terminal
    ));
    out.push_str("[theme]\n# name = \"graphite\"       # a file in themes/\n");
    for (k, c) in [
        ("text", d.theme.text),
        ("muted", d.theme.muted),
        ("accent", d.theme.accent),
        ("panel", d.theme.panel),
        ("background", d.theme.background),
        ("warning", d.theme.warning),
        ("danger", d.theme.danger),
    ] {
        // Commented out: colours set here would cover any named theme.
        out.push_str(&format!("# {k} = \"{}\"\n", hex(c)));
    }
    out.push_str(&format!(
        "\n[playback]\nseek = {}\nseek_long = {}\nvolume_step = {}\nspeed_step = {}\nsub_delay_step = {}\naudio_lang = \"\"   # e.g. \"jpn,ja\"\nsub_lang = \"\"     # e.g. \"eng,en\"\nauto_skip = []     # e.g. [\"opening\", \"ending\"]\n\n",
        d.playback.seek, d.playback.seek_long, d.playback.volume_step, d.playback.speed_step, d.playback.sub_delay_step
    ));
    out.push_str("[subtitles]\nscale = 1.0\nfont = \"\"\nkeep_ass_style = true\n# border = 2.4\n# position = 100\n\n");
    out.push_str("[engine]\n# sharpen = 0.45\n[engine.options]\n# hwdec = \"auto-copy\"\n\n");
    out.push_str("[aliases]\n# op = \"+90\"\n# subs_en = \"sub eng\"\n\n");
    out.push_str("[keys.playback]\n");
    for s in ACTIONS {
        for k in s.keys {
            let key = if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                k.to_string()
            } else {
                format!("{k:?}")
            };
            out.push_str(&format!("# {key} = \"{}\"\n", s.name));
        }
    }
    out.push_str("\n[profiles.cinema.ui]\ncontrols = \"hidden\"\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(origin: &str, text: &str) -> Layer {
        Layer::parse(origin, text).unwrap()
    }

    fn no_themes() -> PathBuf {
        PathBuf::from("/nonexistent-themes")
    }

    #[test]
    fn precedence_is_defaults_file_profile_cli() {
        let file = layer(
            "config.toml",
            "profile = \"cinema\"\n[ui]\nhide_after = 4\nglyphs = \"ascii\"\n[profiles.cinema.ui]\nhide_after = 1\ncontrols = \"hidden\"\n",
        );
        let cli = Layer::from_overrides(&["ui.controls=always".into()]).unwrap();
        let s = resolve(&[file, cli], None, &no_themes()).unwrap();
        assert_eq!(s.ui.glyphs, Glyphs::Ascii);
        assert_eq!(s.ui.hide_after, 1.0);
        assert_eq!(s.ui.controls, Controls::Always);
        assert_eq!(s.origins["ui.hide_after"], "profile cinema");
        assert_eq!(s.origins["ui.controls"], "command line");
        assert_eq!(s.origins["ui.glyphs"], "config.toml");
        assert!(!s.origins.contains_key("ui.timeline"));
    }

    #[test]
    fn a_missing_theme_is_named_and_only_a_typed_one_is_refused() {
        let file = || layer("config.toml", "[theme]\nname = \"mine\"\naccent = \"#ff0000\"\n");
        let s = resolve(&[file()], None, &no_themes()).unwrap();
        assert_eq!(s.missing_theme.as_deref(), Some("mine"));
        // Colours set beside the name still count.
        assert_ne!(s.theme.accent, Theme::default().accent);
        assert_eq!(s.theme.text, Theme::default().text);
        let typed = |name: &str| Layer::from_overrides(&[format!("theme.name={name}")]).unwrap();
        let err = resolve(&[file(), typed("draclua")], None, &no_themes()).unwrap_err();
        assert!(err.contains("draclua"), "{err}");
        let s = resolve(&[file(), typed("dracula")], None, &no_themes()).unwrap();
        assert_eq!(s.missing_theme, None);
    }

    #[test]
    fn a_slow_disk_holds_nobody_up_and_gets_the_newest_value() {
        let (started, starts) = channel();
        let (go, gate) = channel::<()>();
        let (woke, wakes) = channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let log = written.clone();
        let saver = Saver::spawn(
            move |key, value| {
                started.send(()).unwrap();
                // Not for ever: more writes than expected fail below.
                let _ = gate.recv_timeout(std::time::Duration::from_secs(20));
                log.lock().unwrap().push((key.to_owned(), value.map(|v| v.to_string())));
                if key == "ui.glyphs" { Err("full".into()) } else { Ok(()) }
            },
            move || woke.send(()).unwrap(),
        )
        .unwrap();
        saver.set("subtitles.scale", Some(1.1.into()));
        starts.recv().unwrap();
        // The disk is busy with the first value while the rest arrives.
        for v in [1.2, 1.3, 1.4] {
            saver.set("subtitles.scale", Some(v.into()));
        }
        saver.set("ui.glyphs", None);
        assert!(written.lock().unwrap().is_empty() && saver.written().is_empty());
        for _ in 0..3 {
            go.send(()).unwrap();
        }
        saver.flush();
        let entry = |key: &str, value: Option<&str>| (key.to_owned(), value.map(str::to_owned));
        assert_eq!(
            *written.lock().unwrap(),
            [
                entry("subtitles.scale", Some("1.1")),
                entry("subtitles.scale", Some("1.4")),
                entry("ui.glyphs", None)
            ]
        );
        wakes.recv().unwrap();
        let told = |key, id, error: Option<&str>| Written {
            key,
            id,
            error: error.map(str::to_owned),
        };
        assert_eq!(
            saver.written(),
            [
                told("subtitles.scale", 1, None),
                told("subtitles.scale", 4, None),
                told("ui.glyphs", 5, Some("full"))
            ]
        );
        assert!(saver.written().is_empty());
    }

    #[test]
    fn unknown_keys_name_their_place() {
        let err = resolve(&[layer("config.toml", "[ui]\nglyfs = \"ascii\"\n")], None, &no_themes()).unwrap_err();
        assert!(err.contains("[ui]") && err.contains("glyfs"), "{err}");
        let err = Layer::parse("config.toml", "[ui]\ncontrols = \n").err().unwrap();
        assert!(err.contains("line 2"), "{err}");
    }

    #[test]
    fn remaps_unbind_and_protect_quit() {
        let s = resolve(
            &[layer("c", "[keys.playback]\nh = \"none\"\nn = \"next\"\n")],
            None,
            &no_themes(),
        )
        .unwrap();
        assert_eq!(s.keys.get("h"), None);
        assert_eq!(s.keys.get("n"), Some(ActionId::Next));
        assert_eq!(s.keys.get("left"), Some(ActionId::SeekBack));
        let err = resolve(&[layer("c", "[keys.playback]\nq = \"none\"\n")], None, &no_themes()).unwrap_err();
        assert!(err.contains("quit"), "{err}");
        let err = resolve(
            &[layer("c", "[keys.playback]\nq = \"launch-rockets\"\n")],
            None,
            &no_themes(),
        )
        .unwrap_err();
        assert!(err.contains("unknown action"), "{err}");
    }

    #[test]
    fn bundled_themes_resolve_without_files() {
        assert!(THEMES.contains_key("tokyo-night"));
        for name in THEMES.keys() {
            let layer = Layer::from_overrides(&[format!("theme.name={name}")]).unwrap();
            let theme = resolve(&[layer], None, &no_themes()).unwrap().theme;
            assert_eq!(theme.name.as_ref(), Some(name));
            let p = theme.palette(None, None);
            // Solarized Light is the palest pair: 5.0 on the panel.
            let (plain, row) = (contrast(p.text, p.panel), contrast(p.text, p.row));
            assert!(plain > 4.5 && row > 4.2, "{name}: {plain:.1} and {row:.1}");
        }
    }

    #[test]
    fn the_default_palette_follows_the_terminal_and_stays_readable() {
        let theme = Theme::default();
        for (ink, paper, accent) in [
            ([0xd8, 0xd8, 0xdc], [0x10, 0x10, 0x14], [0xb9, 0xa7, 0xf5]),
            ([0x20, 0x20, 0x20], [0xfa, 0xf8, 0xf4], [0x59, 0x3d, 0xc2]),
        ] {
            let p = theme.palette(Some(ink), Some(paper));
            assert_eq!((p.text, p.accent), (ink, accent));
            assert_ne!(p.panel, paper, "the picture would show through the panel");
            for (name, c, least) in [
                ("text", p.text, 7.0),
                ("muted", p.muted, 4.5),
                ("accent", p.accent, 4.5),
                ("warning", p.warning, 4.5),
                ("danger", p.danger, 4.5),
            ] {
                for under in [p.panel, p.row] {
                    // On the cursor row small print may be a little weaker.
                    let least: f32 = if under == p.row { least - 1.2 } else { least };
                    let got = contrast(c, under);
                    assert!(got >= least, "{name} on {under:?}: {got:.1}");
                }
            }
        }
        // A panel alone never hides the words on it.
        let half = Theme {
            panel: Color::Rgb(0xff, 0xff, 0xff),
            ..Theme::default()
        };
        let p = half.palette(Some([0xd8; 3]), Some([0x10; 3]));
        assert!(contrast(p.text, p.panel) > 7.0);
        // Solarized, dark and light: soft terminals keep their small print.
        for (ink, paper) in [
            ([0x83, 0x94, 0x96], [0x00, 0x2b, 0x36]),
            ([0x65, 0x7b, 0x83], [0xfd, 0xf6, 0xe3]),
        ] {
            let p = theme.palette(Some(ink), Some(paper));
            assert!(contrast(p.muted, p.panel) >= 3.0, "{ink:?}");
            assert!(contrast(p.muted, p.row) >= 3.0, "{ink:?}");
            assert_ne!(p.muted, p.text, "{ink:?}");
        }
    }

    #[test]
    fn the_default_palette_overrides_a_named_theme() {
        let file = layer(
            "c",
            "[theme]\nname = \"tokyo-night\"\n[profiles.old.ui]\nreduced_motion = true\n",
        );
        let picked = Layer::from_overrides(&["theme.name=default".into()]).unwrap();
        // The profile holds a setting that no longer exists.
        let theme = resolve(&[file, picked], Some("old"), &no_themes()).unwrap().theme;
        assert_eq!(theme.text, Theme::default().text);
    }

    #[test]
    fn themes_are_colours_only() {
        let dir = std::env::temp_dir().join(format!("tp-theme-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("dusk.toml"),
            "[theme]\naccent = \"#112233\"\nmuted = \"#445566\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("evil.toml"), "[theme]\ncommand = \"rm -rf ~\"\n").unwrap();
        let s = resolve(
            &[layer("c", "[theme]\nname = \"dusk\"\nmuted = \"#000000\"\n")],
            None,
            &dir,
        )
        .unwrap();
        assert_eq!(s.theme.accent, Color::Rgb(0x11, 0x22, 0x33));
        assert_eq!(s.theme.muted, Color::Rgb(0, 0, 0));
        let err = resolve(&[layer("c", "[theme]\nname = \"evil\"\n")], None, &dir).unwrap_err();
        assert!(err.contains("command"), "{err}");
        let err = resolve(&[layer("c", "[theme]\nname = \"../x\"\n")], None, &dir).unwrap_err();
        assert!(err.contains("plain file name"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn engine_options_cannot_take_the_screen() {
        for own in [
            "vo = \"gpu\"",
            "prefetch-playlist = \"yes\"",
            "demuxer-thread = \"no\"",
            "use-filedir-conf = \"yes\"",
            "sub-demuxer = \"auto\"",
            "audio-demuxer = \"auto\"",
            "load-console = \"yes\"",
            "osd-level = \"1\"",
            "osd-msg1 = \"x\"",
        ] {
            let file = format!("[engine.options]\n{own}\n");
            let err = resolve(&[layer("c", &file)], None, &no_themes()).unwrap_err();
            assert!(err.contains("owned by the player"), "{err}");
        }
        let s = resolve(
            &[layer("c", "[engine.options]\nhwdec = \"no\"\nprofile = \"fast\"\n")],
            None,
            &no_themes(),
        )
        .unwrap();
        assert_eq!(s.engine.options["hwdec"], "no");
    }

    #[test]
    fn aliases_are_complete_builtin_commands() {
        let load = |entry: &str| resolve(&[layer("c", &format!("[aliases]\n{entry}"))], None, &no_themes());
        let s = load(r#"intro = "seek +90""#).unwrap();
        assert_eq!(
            crate::command::resolve("intro", &s.aliases),
            crate::command::parse("seek +90")
        );
        assert!(crate::command::resolve("intro 5", &s.aliases).is_err());
        for entry in [
            r#"q = "help""#,
            r#"seek = "quit""#,
            r#"a = "a""#,
            r#"a = "speed 99""#,
            r#"a = "seek""#,
        ] {
            assert!(load(entry).is_err(), "{entry}");
        }
    }

    #[test]
    fn sample_config_parses_back_to_defaults() {
        let s = resolve(&[layer("sample", &sample())], None, &no_themes()).unwrap();
        let d = Settings::default();
        assert_eq!(s.ui, d.ui);
        assert_eq!(s.theme, d.theme);
        assert_eq!(s.playback, d.playback);
        assert_eq!(s.keys, d.keys);
    }

    #[test]
    fn saving_changes_one_value_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("tp-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        let text = "# mine\n[ui]\nglyphs = \"ascii\"  # keep\n\n[subtitles]\nscale = 1.2\n";
        std::fs::write(&file, text).unwrap();
        save(Some(&file), "subtitles.scale", Some(1.5.into())).unwrap();
        save(Some(&file), "theme.name", Some("tokyo-night".into())).unwrap();
        let after = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            after,
            "# mine\n[ui]\nglyphs = \"ascii\"  # keep\n\n[subtitles]\nscale = 1.5\n\n[theme]\nname = \"tokyo-night\"\n"
        );
        let s = load(None, &[], Some(&file)).unwrap();
        assert_eq!((s.subtitles.scale, s.theme.name.as_deref()), (1.5, Some("tokyo-night")));

        // A missing file is created, and a link keeps pointing at its target.
        let fresh = dir.join("new/config.toml");
        save(Some(&fresh), "ui.thumbnails", Some(false.into())).unwrap();
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "[ui]\nthumbnails = false\n");
        let link = dir.join("link.toml");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        save(Some(&link), "ui.glyphs", Some("unicode".into())).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("glyphs = \"unicode\"  # keep")
        );

        // Inline tables take the key in place; a broken file is left alone.
        std::fs::write(&file, "theme = { name = \"dracula\" }\n").unwrap();
        save(Some(&file), "theme.name", Some("oxide".into())).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "theme = { name = \"oxide\" }\n"
        );
        std::fs::write(&file, "[ui\n").unwrap();
        assert!(save(Some(&file), "ui.glyphs", Some("ascii".into())).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[ui\n");
        std::fs::write(&file, "theme = \"dracula\"\n").unwrap();
        assert!(save(Some(&file), "theme.name", Some("oxide".into())).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "no temporary file is left");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What the player writes back when the viewer changes it in a menu.
    const SAVED: [&str; 11] = [
        "theme.name",
        "ui.glyphs",
        "ui.controls",
        "ui.thumbnails",
        "ui.full_terminal",
        "subtitles.scale",
        "subtitles.position",
        "subtitles.keep_ass_style",
        "playback.audio_lang",
        "playback.sub_lang",
        "playback.auto_skip",
    ];

    #[test]
    fn every_saved_setting_loads_back_and_defaults_leave_the_file() {
        let dir = std::env::temp_dir().join(format!("tp-saved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("config.toml");
        let mut s = Settings::default();
        s.theme.name = Some("dracula".into());
        s.ui.glyphs = Glyphs::Ascii;
        s.ui.controls = Controls::Hidden;
        s.ui.thumbnails = false;
        s.ui.full_terminal = true;
        s.subtitles.scale = 1.6;
        s.subtitles.position = Some(84.0);
        s.subtitles.keep_ass_style = false;
        s.playback.audio_lang = "jpn".into();
        s.playback.sub_lang = "eng".into();
        s.playback.auto_skip = vec!["opening".into(), "ending".into()];
        for key in SAVED {
            save(Some(&file), key, saved(&s, key)).unwrap();
        }
        let back = load(None, &[], Some(&file)).unwrap();
        assert_eq!((&back.ui, &back.subtitles), (&s.ui, &s.subtitles));
        assert_eq!(back.theme.name, s.theme.name);
        assert_eq!(
            (
                back.playback.audio_lang,
                back.playback.sub_lang,
                back.playback.auto_skip
            ),
            (s.playback.audio_lang, s.playback.sub_lang, s.playback.auto_skip)
        );

        let d = Settings::default();
        for key in SAVED {
            save(Some(&file), key, saved(&d, key)).unwrap();
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for key in ["name", "position", "audio_lang", "sub_lang"] {
            assert!(!text.contains(key), "{key} is left in\n{text}");
        }
        assert_eq!(load(None, &[], Some(&file)).unwrap().ui, d.ui);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_refuses_files_it_should_not_replace() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tp-refuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let gone = dir.join("gone.toml");
        std::os::unix::fs::symlink(dir.join("moved.toml"), &gone).unwrap();
        let err = save(Some(&gone), "ui.glyphs", Some("ascii".into())).unwrap_err();
        assert!(err.ends_with("links to a missing file"), "{err}");
        assert!(std::fs::symlink_metadata(&gone).unwrap().file_type().is_symlink());

        let locked = dir.join("locked.toml");
        std::fs::write(&locked, "[ui]\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o444)).unwrap();
        let err = save(Some(&locked), "ui.glyphs", Some("ascii".into())).unwrap_err();
        assert!(err.ends_with("is read-only"), "{err}");

        let shared = dir.join("shared.toml");
        std::fs::write(&shared, "").unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o664)).unwrap();
        save(Some(&shared), "ui.glyphs", Some("ascii".into())).unwrap();
        let mode = std::fs::metadata(&shared).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o664, "the file keeps its mode");

        // One the player makes may hold what others should not read, and a
        // plain name stands for a file right here.
        let own = PathBuf::from(format!("kinetty-test-{}.toml", std::process::id()));
        let saved = save(Some(&own), "ui.glyphs", Some("ascii".into()));
        let mode = std::fs::metadata(&own).map(|m| m.permissions().mode() & 0o777);
        let _ = std::fs::remove_file(&own);
        assert_eq!((saved, mode.unwrap()), (Ok(()), 0o600));

        // What an editor saves in between stays.
        let edited = || std::fs::write(&shared, "# mine\n[ui]\n").unwrap();
        assert_eq!(
            save_once(Some(&shared), "ui.glyphs", Some("ascii".into()), edited),
            Ok(false)
        );
        save(Some(&shared), "ui.glyphs", Some("ascii".into())).unwrap();
        let text = std::fs::read_to_string(&shared).unwrap();
        assert!(text.contains("# mine") && text.contains("ascii"), "{text}");

        let broken = dir.join("broken.toml");
        std::fs::write(&broken, "[ui]\nglyphs = \n").unwrap();
        let err = save(Some(&broken), "ui.glyphs", Some("ascii".into())).unwrap_err();
        assert!(err.contains("line 2"), "{err}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_other_name_of_an_option_gets_past_the_player() {
        for name in [
            "scripts",
            "scripts-append",
            "script-append",
            "reset-on-next-file-append",
            "no-idle",
            "no-demuxer-thread",
        ] {
            assert!(engine_option_conflict(name).is_some(), "{name}");
        }
        for name in ["glsl-shaders-append", "no-sub-visibility", "sub-font", "script-opts"] {
            assert!(engine_option_conflict(name).is_none(), "{name}");
        }
    }
}

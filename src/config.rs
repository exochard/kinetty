//! Settings: built-in defaults, then the user's config file, then a named
//! profile, then command-line overrides. Every layer is plain TOML data; a
//! theme holds colours only and cannot launch anything.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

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
    pub danger: Color,
}

pub static THEMES: std::sync::LazyLock<BTreeMap<String, toml::Table>> =
    std::sync::LazyLock::new(|| toml::from_str(include_str!("themes.toml")).expect("bundled theme data"));

impl Default for Theme {
    fn default() -> Self {
        Theme {
            name: None,
            text: Color::Rgb(0xec, 0xe8, 0xdf),
            muted: Color::Rgb(0x9a, 0x9d, 0xa3),
            accent: Color::Rgb(0xb9, 0xa7, 0xf5),
            panel: Color::Rgb(0x1b, 0x1c, 0x20),
            background: Color::Terminal,
            danger: Color::Rgb(0xe8, 0x8a, 0x80),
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
    /// Dotted key -> layer that set it, for diagnostics.
    pub origins: BTreeMap<String, String>,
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
            origins: BTreeMap::new(),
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
    let base = key
        .strip_prefix("ctrl-")
        .or_else(|| key.strip_prefix("alt-"))
        .or_else(|| key.strip_prefix("shift-"))
        .unwrap_or(key);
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
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => THEMES
                .get(name)
                .cloned()
                .ok_or_else(|| format!("unknown theme {name:?}"))?,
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
        origins,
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
        "load-scripts",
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
    ];
    if owned.contains(&name) || name.starts_with("input-") || name.starts_with("vo-") {
        Some("is owned by the player")
    } else {
        None
    }
}

/// Load the user's settings. A missing file means defaults.
pub fn load(profile: Option<&str>, overrides: &[String], file: Option<&Path>) -> Result<Settings, String> {
    let dir = config_dir();
    let path = file.map(Path::to_path_buf).unwrap_or_else(|| dir.join("config.toml"));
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
        ("danger", d.theme.danger),
    ] {
        out.push_str(&format!("{k} = \"{}\"\n", hex(c)));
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
            assert_ne!(theme.text, theme.panel);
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
        let err = resolve(&[layer("c", "[engine.options]\nvo = \"gpu\"\n")], None, &no_themes()).unwrap_err();
        assert!(err.contains("owned by the player"), "{err}");
        let s = resolve(&[layer("c", "[engine.options]\nhwdec = \"no\"\n")], None, &no_themes()).unwrap();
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
}

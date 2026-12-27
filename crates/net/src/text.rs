//! Server text components, rendered two ways that cannot be mixed up.
//!
//! [`DisplayText`] is for the screen and follows the player's language and key binds.
//! [`SendText`] is for anything that goes back to a server (sign lines, anvil names, book pages): it is
//! built only from the game's default English and default keys, so it is the same for every player and a
//! server learns nothing from translation-key or key-bind probes.
use crate::nbt::Tag;
use std::collections::HashMap;

const MAX_TEXT: usize = 8192;
const MAX_DEPTH: u32 = 64;

fn parse(json: &[u8]) -> Result<HashMap<String, String>, serde_json::Error> { serde_json::from_slice(json) }

/// `assets/minecraft/lang/en_us.json` from the user's own jar, and nothing merged into it.
#[derive(Default)]
pub struct DefaultEnglish(HashMap<String, String>);
impl DefaultEnglish {
    /// Pass only the jar's file: never a resource pack's or a mod's.
    pub fn from_jar_json(json: &[u8]) -> Result<Self, serde_json::Error> { parse(json).map(DefaultEnglish) }
}

/// The player's language with resource packs applied. For display only.
#[derive(Default)]
pub struct DisplayLanguage(HashMap<String, String>);
impl DisplayLanguage {
    pub fn from_json(json: &[u8]) -> Result<Self, serde_json::Error> { parse(json).map(DisplayLanguage) }
    /// Adds a resource pack's entries on top.
    pub fn overlay(&mut self, json: &[u8]) -> Result<(), serde_json::Error> {
        self.0.extend(parse(json)?);
        Ok(())
    }
}

/// Text for the screen. There is no way to send it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayText(String);
impl DisplayText {
    pub fn as_str(&self) -> &str { &self.0 }
    pub fn into_string(self) -> String { self.0 }
}

/// Text that may go back to a server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SendText(String);
impl SendText {
    /// What the player typed themselves.
    pub fn typed(s: &str) -> SendText { SendText(s.to_string()) }
    pub fn as_str(&self) -> &str { &self.0 }
}

/// Default keys of the vanilla key binds: a translation key, or a literal for letters and digits.
/// From memory of the vanilla controls screen; not checked against the game.
const DEFAULT_KEYS: &[(&str, &str)] = &[
    ("key.forward", "W"), ("key.left", "A"), ("key.back", "S"), ("key.right", "D"),
    ("key.jump", "key.keyboard.space"), ("key.sneak", "key.keyboard.left.shift"), ("key.sprint", "key.keyboard.left.control"),
    ("key.inventory", "E"), ("key.swapOffhand", "F"), ("key.drop", "Q"),
    ("key.use", "key.mouse.right"), ("key.attack", "key.mouse.left"), ("key.pickItem", "key.mouse.middle"),
    ("key.chat", "T"), ("key.playerlist", "key.keyboard.tab"), ("key.command", "key.keyboard.slash"),
    ("key.socialInteractions", "P"), ("key.screenshot", "key.keyboard.f2"), ("key.togglePerspective", "key.keyboard.f5"),
    ("key.fullscreen", "key.keyboard.f11"), ("key.advancements", "L"),
    ("key.saveToolbarActivator", "C"), ("key.loadToolbarActivator", "X"),
    ("key.smoothCamera", "key.keyboard.unknown"), ("key.spectatorOutlines", "key.keyboard.unknown"),
    ("key.hotbar.1", "1"), ("key.hotbar.2", "2"), ("key.hotbar.3", "3"), ("key.hotbar.4", "4"), ("key.hotbar.5", "5"),
    ("key.hotbar.6", "6"), ("key.hotbar.7", "7"), ("key.hotbar.8", "8"), ("key.hotbar.9", "9"),
];

fn default_key<'a>(bind: &'a str, lang: impl Fn(&str) -> Option<&'a str>) -> String {
    match DEFAULT_KEYS.iter().find(|k| k.0 == bind) {
        Some(&(_, key)) => lang(key).unwrap_or(key).to_string(),
        None => bind.to_string(),
    }
}

struct Render<'a> {
    lang: &'a HashMap<String, String>,
    /// The key bound by the player; None means use the default.
    bound: Option<&'a dyn Fn(&str) -> Option<String>>,
    /// Readable stand-ins for a few messages when no language is loaded (display only).
    display: bool,
}

impl Render<'_> {
    fn append(&self, t: &Tag, out: &mut String, depth: u32) {
        if depth > MAX_DEPTH || out.len() >= MAX_TEXT { return; }
        match t {
            Tag::String(s) => push(out, s),
            Tag::Byte(v) => push(out, &v.to_string()),
            Tag::Short(v) => push(out, &v.to_string()),
            Tag::Int(v) => push(out, &v.to_string()),
            Tag::Long(v) => push(out, &v.to_string()),
            Tag::Float(v) => push(out, &v.to_string()),
            Tag::Double(v) => push(out, &v.to_string()),
            Tag::List(l) => l.iter().for_each(|t| self.append(t, out, depth + 1)),
            Tag::Compound(_) => {
                if let Some(s) = t.get("text").or_else(|| t.get("")) {
                    self.append(s, out, depth + 1);
                } else if let Some(key) = t.get("translate").and_then(Tag::as_str) {
                    self.translate(t, key, out, depth);
                } else if let Some(bind) = t.get("keybind").and_then(Tag::as_str) {
                    let mine = self.bound.and_then(|f| f(bind));
                    push(out, &mine.unwrap_or_else(|| default_key(bind, |k| self.lang.get(k).map(String::as_str))));
                } else if let Some(s) = t.get("selector").and_then(Tag::as_str) {
                    push(out, s);
                }
                if let Some(e) = t.get("extra") { self.append(e, out, depth + 1); }
            }
            Tag::End | Tag::Array => {}
        }
    }

    fn translate(&self, t: &Tag, key: &str, out: &mut String, depth: u32) {
        let args: Vec<String> = match t.get("with") {
            Some(Tag::List(l)) => l.iter().take(16).map(|a| {
                let mut s = String::new();
                self.append(a, &mut s, depth + 1);
                s
            }).collect(),
            _ => Vec::new(),
        };
        let fallback = t.get("fallback").and_then(Tag::as_str);
        match self.lang.get(key).map(String::as_str).or(fallback) {
            Some(pattern) => substitute(pattern, &args, out),
            None => {
                let builtin = match key {
                    "chat.type.text" => Some("<%s> %s"),
                    "chat.type.announcement" => Some("[%s] %s"),
                    "chat.type.emote" => Some("* %s %s"),
                    "multiplayer.player.joined" => Some("%s joined the game"),
                    "multiplayer.player.left" => Some("%s left the game"),
                    _ => None,
                };
                match builtin.filter(|_| self.display) {
                    Some(p) => substitute(p, &args, out),
                    None => {
                        substitute(key, &args, out);
                        if self.display && !args.is_empty() { push(out, &format!(" [{}]", args.join(", "))); }
                    }
                }
            }
        }
    }
}

/// Appends up to the length limit, cut at a character boundary.
fn push(out: &mut String, s: &str) {
    let mut n = s.len().min(MAX_TEXT.saturating_sub(out.len()));
    while !s.is_char_boundary(n) { n -= 1; }
    out.push_str(&s[..n]);
}

/// The game's format strings: `%s`, `%1$s` and `%%`.
fn substitute(pattern: &str, args: &[String], out: &mut String) {
    let mut rest = pattern;
    let mut next = 0;
    while let Some(i) = rest.find('%') {
        if out.len() >= MAX_TEXT { return; }
        push(out, &rest[..i]);
        rest = &rest[i + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if let Some(r) = rest.strip_prefix('%') {
            push(out, "%");
            rest = r;
        } else if let Some(r) = rest.strip_prefix('s') {
            push(out, args.get(next).map_or("", String::as_str));
            next += 1;
            rest = r;
        } else if digits > 0 && rest[digits..].starts_with("$s") {
            let n: usize = rest[..digits].parse().unwrap_or(0);
            push(out, args.get(n.wrapping_sub(1)).map_or("", String::as_str));
            rest = &rest[digits + 2..];
        } else {
            push(out, "%");
        }
    }
    push(out, rest);
}

/// For the screen. `bound` gives the name of the key the player has on a bind.
pub fn for_display(t: &Tag, lang: &DisplayLanguage, bound: Option<&dyn Fn(&str) -> Option<String>>) -> DisplayText {
    let mut out = String::new();
    Render { lang: &lang.0, bound, display: true }.append(t, &mut out, 0);
    DisplayText(out)
}

/// For sending back to a server. Takes nothing that differs between players.
pub fn for_sending(t: &Tag, english: &DefaultEnglish) -> SendText {
    let mut out = String::new();
    Render { lang: &english.0, bound: None, display: false }.append(t, &mut out, 0);
    SendText(out)
}

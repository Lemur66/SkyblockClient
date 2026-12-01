//! Menus (chest screens), the inventory, and text with colours.

use horizon_core::nbt::{JavaString, Tag};
use horizon_protocol::item::{Component, Stack, component};

/// A run of text in one colour (`0xRRGGBB`).
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub color: u32,
}

/// A line of coloured text.
pub type Line = Vec<Span>;

pub fn line_text(line: &[Span]) -> String {
    line.iter().map(|s| s.text.as_str()).collect()
}

const WHITE: u32 = 0xffffff;

/// Minecraft's 16 named colours (also the legacy `§0`-`§f` codes).
const COLORS: [(&str, u32); 16] = [
    ("black", 0x000000),
    ("dark_blue", 0x0000aa),
    ("dark_green", 0x00aa00),
    ("dark_aqua", 0x00aaaa),
    ("dark_red", 0xaa0000),
    ("dark_purple", 0xaa00aa),
    ("gold", 0xffaa00),
    ("gray", 0xaaaaaa),
    ("dark_gray", 0x555555),
    ("blue", 0x5555ff),
    ("green", 0x55ff55),
    ("aqua", 0x55ffff),
    ("red", 0xff5555),
    ("light_purple", 0xff55ff),
    ("yellow", 0xffff55),
    ("white", 0xffffff),
];

fn named_color(name: &str) -> Option<u32> {
    if let Some(hex) = name.strip_prefix('#') {
        return u32::from_str_radix(hex, 16).ok();
    }
    COLORS.iter().find(|(n, _)| *n == name).map(|&(_, c)| c)
}

fn get<'t>(tag: &'t Tag, key: &str) -> Option<&'t Tag> {
    match tag {
        Tag::Compound(map) => map.get(&JavaString::from(key)),
        _ => None,
    }
}

fn string(tag: &Tag) -> Option<String> {
    match tag {
        Tag::String(s) => Some(s.to_string_lossy()),
        _ => None,
    }
}

/// Append `text`, honouring legacy `§` colour codes inside it.
fn push_legacy(out: &mut Line, text: &str, color: &mut u32) {
    let mut chars = text.chars();
    let mut run = String::new();
    while let Some(c) = chars.next() {
        if c == '§' {
            if let Some(code) = chars.next() {
                if !run.is_empty() {
                    out.push(Span { text: std::mem::take(&mut run), color: *color });
                }
                if let Some(d) = code.to_digit(16) {
                    *color = COLORS[d as usize].1;
                } else if code == 'r' {
                    *color = WHITE;
                }
                // Formatting codes (bold, italic...) are ignored.
            }
        } else {
            run.push(c);
        }
    }
    if !run.is_empty() {
        out.push(Span { text: run, color: *color });
    }
}

fn walk(tag: &Tag, inherited: u32, out: &mut Line, depth: usize) {
    if depth > 16 {
        return;
    }
    match tag {
        Tag::String(s) => {
            let mut c = inherited;
            push_legacy(out, &s.to_string_lossy(), &mut c);
        }
        Tag::List(items) => {
            for t in items {
                walk(t, inherited, out, depth + 1);
            }
        }
        Tag::Compound(_) => {
            let color = get(tag, "color").and_then(string).and_then(|c| named_color(&c)).unwrap_or(inherited);
            let mut c = color;
            if let Some(text) = get(tag, "text").and_then(string) {
                push_legacy(out, &text, &mut c);
            } else if let Some(key) = get(tag, "translate").and_then(string) {
                let fallback = get(tag, "fallback").and_then(string);
                push_legacy(out, fallback.as_deref().unwrap_or(&key), &mut c);
            } else if let Some(Tag::Compound(_)) | Some(Tag::String(_)) = get(tag, "") {
                walk(get(tag, "").unwrap(), color, out, depth + 1);
            }
            if let Some(Tag::List(extra)) = get(tag, "extra") {
                for t in extra {
                    walk(t, color, out, depth + 1);
                }
            }
        }
        _ => {}
    }
}

/// A text component as coloured spans.
pub fn spans(tag: &Tag) -> Line {
    let mut out = Vec::new();
    walk(tag, WHITE, &mut out, 0);
    out
}

/// What the UI shows for one item.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemView {
    /// `minecraft:diamond`
    pub id: String,
    pub count: i32,
    pub name: Line,
    pub lore: Vec<Line>,
}

impl ItemView {
    pub fn of(stack: &Stack, item_names: &[String]) -> Self {
        let id = item_names.get(stack.item as usize).cloned().unwrap_or_default();
        let name = match stack.component(component::CUSTOM_NAME).or_else(|| stack.component(component::ITEM_NAME)) {
            Some(Component::Text(t)) => spans(t),
            _ => {
                // A plain item: its id, made readable.
                let short = id.strip_prefix("minecraft:").unwrap_or(&id);
                let mut words: String = short.replace('_', " ");
                if let Some(first) = words.get_mut(0..1) {
                    first.make_ascii_uppercase();
                }
                vec![Span { text: words, color: WHITE }]
            }
        };
        let lore = match stack.component(component::LORE) {
            Some(Component::Lore(lines)) => lines.iter().map(spans).collect(),
            _ => Vec::new(),
        };
        Self { id, count: stack.count, name, lore }
    }

    /// Menu filler (glass panes named nothing): the UI leaves these out.
    pub fn is_filler(&self) -> bool {
        self.id.ends_with("stained_glass_pane") && line_text(&self.name).trim().is_empty()
    }
}

/// An open menu.
#[derive(Clone, Debug, Default)]
pub struct Menu {
    pub container: i32,
    /// The menu type's registry id (0-5: chest of 1-6 rows).
    pub kind: i32,
    pub title: Line,
    /// Every slot: the menu's own, then the player's inventory.
    pub slots: Vec<Option<ItemView>>,
    pub raw: Vec<Option<Stack>>,
    pub state: i32,
}

impl Menu {
    /// Rows of the menu's own grid (chest menus); 0 for other menu types.
    pub fn rows(&self) -> usize {
        if (0..=5).contains(&self.kind) { self.kind as usize + 1 } else { 0 }
    }
    /// Number of the menu's own slots (before the player's inventory).
    pub fn own_slots(&self) -> usize {
        if self.rows() > 0 { self.rows() * 9 } else { self.slots.len().saturating_sub(36) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_from_components_and_legacy_codes() {
        let s = |t: &str| Tag::String(t.into());
        let mut map = std::collections::BTreeMap::new();
        map.insert(JavaString::from("text"), s("Aspect"));
        map.insert(JavaString::from("color"), s("blue"));
        map.insert(JavaString::from("extra"), Tag::List(vec![s(" of the §cEnd")]));
        let tag = Tag::Compound(map.into_iter().collect());
        let l = spans(&tag);
        assert_eq!(line_text(&l), "Aspect of the End");
        assert_eq!(l[0].color, 0x5555ff);
        assert_eq!(l.last().unwrap().color, 0xff5555, "§c switches to red");
        assert_eq!(l[1].color, 0x5555ff, "extra inherits the parent's colour");
        assert_eq!(named_color("#12abef"), Some(0x12abef));
    }
}

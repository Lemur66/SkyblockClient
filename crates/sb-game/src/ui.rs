//! SkyblockClient's own interface, drawn with the overlay: the HUD
//! (crosshair, hotbar, chat) and menus as card grids instead of chest screens.

use sb_client::menu::{ItemView, Line, Menu, line_text};
use sb_render::ui::{Font, Rect, rgba};

pub const SCALE: f32 = 2.0;
const LINE: f32 = 9.0 * SCALE;
const CELL_W: f32 = 132.0;
const CELL_H: f32 = 58.0;
const GAP: f32 = 6.0;

fn rect(out: &mut Vec<Rect>, x: f32, y: f32, w: f32, h: f32, color: u32) {
    out.push(Rect { x, y, w, h, color });
}

/// Draw a coloured line, clipped to `max_chars`; returns its width.
fn line(out: &mut Vec<Rect>, font: &Font, x: f32, y: f32, scale: f32, l: &Line, max_chars: usize) -> f32 {
    let mut pen = x;
    let mut left = max_chars;
    for span in l {
        if left == 0 {
            break;
        }
        let text: String = span.text.chars().take(left).collect();
        left -= text.chars().count();
        pen += font.text(out, pen, y, scale, &text, rgba(span.color, 255));
    }
    pen - x
}

/// The menu's card grid: where each of the menu's own slots is drawn.
pub struct MenuLayout {
    pub x: f32,
    pub y: f32,
    pub cols: usize,
    pub rows: usize,
}

impl MenuLayout {
    pub fn new(menu: &Menu, width: f32, height: f32) -> Self {
        let rows = menu.own_slots().div_ceil(9).max(1);
        let cols = 9;
        let w = cols as f32 * (CELL_W + GAP) - GAP;
        let h = rows as f32 * (CELL_H + GAP) - GAP;
        Self { x: ((width - w) / 2.0).floor(), y: ((height - h) / 2.0).floor().max(60.0), cols, rows }
    }

    pub fn cell(&self, slot: usize) -> (f32, f32) {
        let (c, r) = (slot % self.cols, slot / self.cols);
        (self.x + c as f32 * (CELL_W + GAP), self.y + r as f32 * (CELL_H + GAP))
    }

    /// The menu slot under the cursor.
    pub fn hit(&self, menu: &Menu, cx: f32, cy: f32) -> Option<usize> {
        (0..menu.own_slots()).find(|&slot| {
            let (x, y) = self.cell(slot);
            cx >= x && cx < x + CELL_W && cy >= y && cy < y + CELL_H
        })
    }
}

/// A menu as cards; filler panes are left out. Returns the hovered slot.
pub fn menu(out: &mut Vec<Rect>, font: &Font, menu: &Menu, width: f32, height: f32, cursor: (f32, f32)) -> Option<usize> {
    let layout = MenuLayout::new(menu, width, height);
    // Dim the world behind.
    rect(out, 0.0, 0.0, width, height, rgba(0x0b0f1a, 170));
    let title_y = layout.y - 40.0;
    line(out, font, layout.x, title_y, 3.0, &menu.title, 60);
    let hovered = layout.hit(menu, cursor.0, cursor.1);
    for slot in 0..menu.own_slots() {
        let (x, y) = layout.cell(slot);
        let Some(item) = menu.slots.get(slot).cloned().flatten() else { continue };
        if item.is_filler() {
            continue;
        }
        let hot = hovered == Some(slot);
        rect(out, x, y, CELL_W, CELL_H, rgba(if hot { 0x34425e } else { 0x1d2638 }, 235));
        // A stripe in the name's colour.
        let accent = item.name.first().map_or(0xffffff, |s| s.color);
        rect(out, x, y, 4.0, CELL_H, rgba(accent, 255));
        line(out, font, x + 10.0, y + 8.0, SCALE, &item.name, 10);
        let second = item.lore.iter().find(|l| !line_text(l).trim().is_empty());
        if let Some(l) = second {
            line(out, font, x + 10.0, y + 8.0 + LINE, 1.0 + SCALE / 2.0, l, 17);
        }
        if item.count > 1 {
            let n = item.count.to_string();
            let w = font.width(&n, SCALE);
            font.text(out, x + CELL_W - w - 6.0, y + CELL_H - LINE, SCALE, &n, rgba(0xffffff, 255));
        }
    }
    // Hint.
    let hint = "click: select   right click: alternate   shift: quick   Esc: close";
    font.text(out, layout.x, layout.y + layout.rows as f32 * (CELL_H + GAP) + 10.0, 1.5, hint, rgba(0x8892a8, 255));
    if let Some(slot) = hovered
        && let Some(item) = menu.slots.get(slot).cloned().flatten()
        && !item.is_filler()
    {
        tooltip(out, font, &item, cursor, width, height);
    }
    hovered
}

/// An item's full name and lore by the cursor.
fn tooltip(out: &mut Vec<Rect>, font: &Font, item: &ItemView, cursor: (f32, f32), width: f32, height: f32) {
    let lines: Vec<&Line> = std::iter::once(&item.name).chain(item.lore.iter()).take(28).collect();
    let max = lines.iter().map(|l| line_text(l).chars().count()).max().unwrap_or(0).min(48);
    let w = font.width(&"m".repeat(max), SCALE) + 20.0;
    let h = lines.len() as f32 * LINE + 14.0;
    let x = (cursor.0 + 18.0).min(width - w - 4.0).max(4.0);
    let y = (cursor.1 - 10.0).min(height - h - 4.0).max(4.0);
    rect(out, x, y, w, h, rgba(0x10061a, 240));
    rect(out, x, y, w, 2.0, rgba(0x5a2a9a, 255));
    for (i, l) in lines.iter().enumerate() {
        line(out, font, x + 10.0, y + 8.0 + i as f32 * LINE, SCALE, l, 48);
    }
}

/// Crosshair, hotbar and recent chat.
pub fn hud(
    out: &mut Vec<Rect>,
    font: &Font,
    width: f32,
    height: f32,
    hotbar: &[Option<ItemView>],
    selected: usize,
    chat: &[String],
    typing: Option<&str>,
) {
    // Crosshair.
    let (cx, cy) = (width / 2.0, height / 2.0);
    rect(out, cx - 9.0, cy - 1.0, 18.0, 2.0, rgba(0xffffff, 200));
    rect(out, cx - 1.0, cy - 9.0, 2.0, 18.0, rgba(0xffffff, 200));
    // Hotbar: nine name cards.
    let (w, h) = (118.0, 34.0);
    let x0 = ((width - 9.0 * (w + 4.0)) / 2.0).floor();
    let y0 = height - h - 12.0;
    for i in 0..9 {
        let x = x0 + i as f32 * (w + 4.0);
        let sel = i == selected;
        rect(out, x, y0, w, h, rgba(if sel { 0x3b4b6b } else { 0x161c29 }, if sel { 235 } else { 190 }));
        if sel {
            rect(out, x, y0 + h - 3.0, w, 3.0, rgba(0xf0c040, 255));
        }
        font.text(out, x + 4.0, y0 + 4.0, 1.5, &(i + 1).to_string(), rgba(0x8892a8, 255));
        if let Some(Some(item)) = hotbar.get(i) {
            line(out, font, x + 16.0, y0 + 12.0, 1.5, &item.name, 11);
        }
    }
    // Chat: the last lines, bottom left, above the hotbar.
    let mut y = y0 - 16.0 - LINE;
    if let Some(text) = typing {
        rect(out, 8.0, y - 4.0, width - 16.0, LINE + 6.0, rgba(0x000000, 170));
        font.text(out, 14.0, y, SCALE, &format!("{text}_"), rgba(0xffffff, 255));
        y -= LINE + 8.0;
    }
    for msg in chat.iter().rev().take(8) {
        let shown: String = msg.chars().take(((width - 40.0) / (6.0 * SCALE)) as usize).collect();
        let w = font.width(&shown, SCALE);
        rect(out, 8.0, y - 2.0, w + 12.0, LINE, rgba(0x000000, 120));
        font.text(out, 14.0, y, SCALE, &shown, rgba(0xffffff, 255));
        y -= LINE;
    }
}

/// The death screen: click anywhere to respawn.
pub fn death(out: &mut Vec<Rect>, font: &Font, width: f32, height: f32) {
    rect(out, 0.0, 0.0, width, height, rgba(0x400000, 150));
    let title = "You died";
    let w = font.width(title, 5.0);
    font.text(out, (width - w) / 2.0, height / 2.0 - 70.0, 5.0, title, rgba(0xffffff, 255));
    let hint = "click to respawn";
    let w = font.width(hint, SCALE);
    rect(out, (width - w) / 2.0 - 16.0, height / 2.0 + 10.0, w + 32.0, 34.0, rgba(0x1d2638, 235));
    font.text(out, (width - w) / 2.0, height / 2.0 + 20.0, SCALE, hint, rgba(0xffffff, 255));
}

/// How far the block being broken is: a bar under the crosshair.
pub fn breaking(out: &mut Vec<Rect>, width: f32, height: f32, progress: f32) {
    let (w, h) = (60.0, 5.0);
    let (x, y) = ((width - w) / 2.0, height / 2.0 + 18.0);
    rect(out, x - 1.0, y - 1.0, w + 2.0, h + 2.0, rgba(0x000000, 160));
    rect(out, x, y, w * progress.clamp(0.0, 1.0), h, rgba(0xf0c040, 230));
}

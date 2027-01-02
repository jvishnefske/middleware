//! Input fields over a model that may be wrong at any moment.
//!
//! A field shows what the model file holds. While it is being typed into
//! it shows what is typed, and the model gets it when the field is left
//! ([`word`], [`number`]), or with every letter where that is always a
//! valid file ([`lines`]).

use eframe::egui;

/// What a color says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// It holds, it passed.
    Good,
    /// It is broken, it failed.
    Bad,
    /// Neither, and worth a look.
    Look,
}

impl Tone {
    /// The color on the panels of this theme, where it can be read.
    pub fn on(self, ui: &egui::Ui) -> egui::Color32 {
        self.color(ui.visuals().dark_mode)
    }

    fn color(self, dark: bool) -> egui::Color32 {
        match (self, dark) {
            (Self::Good, true) => egui::Color32::LIGHT_GREEN,
            (Self::Good, false) => egui::Color32::from_rgb(0x1b, 0x73, 0x36),
            (Self::Bad, true) => egui::Color32::LIGHT_RED,
            (Self::Bad, false) => egui::Color32::from_rgb(0xb3, 0x26, 0x1e),
            (Self::Look, true) => egui::Color32::from_rgb(0xff, 0xbf, 0x47),
            (Self::Look, false) => egui::Color32::from_rgb(0x8f, 0x58, 0x00),
        }
    }

    /// Writes `text` in this color.
    pub fn say(self, ui: &mut egui::Ui, text: impl Into<egui::RichText>) -> egui::Response {
        ui.colored_label(self.on(ui), text)
    }
}

/// What is being typed into a field, until it is left.
fn draft(ui: &egui::Ui, id: egui::Id) -> Option<String> {
    ui.data(|d| d.get_temp::<String>(id))
}

/// Keeps or drops the draft after the field was shown, and gives what was
/// typed when the field is left.
fn settle(ui: &egui::Ui, id: egui::Id, r: &egui::Response, text: &str) -> Option<String> {
    if r.changed() {
        ui.data_mut(|d| d.insert_temp(id, text.to_owned()));
    }
    if r.has_focus() {
        return None;
    }
    let left = draft(ui, id);
    if left.is_some() {
        ui.data_mut(|d| d.remove::<String>(id));
    }
    left.filter(|_| r.lost_focus())
}

/// A field of the given width, also in a grid, whose columns start narrow,
/// with an edge to see it by.
fn edged(ui: &mut egui::Ui, edit: egui::TextEdit<'_>, width: f32) -> egui::Response {
    let line = ui.visuals().widgets.noninteractive.bg_stroke;
    let height = ui.spacing().interact_size.y;
    ui.scope(|ui| {
        ui.visuals_mut().widgets.inactive.bg_stroke = line;
        ui.add_sized([width, height], edit)
    })
    .inner
}

/// A field for one word or a short text. Gives the new text when it is
/// left changed. `name` says what it is for.
pub fn word(ui: &mut egui::Ui, name: &str, value: &str, width: f32) -> Option<String> {
    let id = egui::Id::unique(("field", name));
    let mut text = draft(ui, id).unwrap_or_else(|| value.to_owned());
    let r = edged(ui, egui::TextEdit::singleline(&mut text).id(id), width);
    let left = settle(ui, id, &r, &text);
    let _ = r.accessible_name(name);
    left.map(|t| t.trim().to_owned()).filter(|t| t != value)
}

/// A number as people write it.
#[must_use]
pub fn plain(v: f64) -> String {
    let size = v.abs();
    if size != 0.0 && !(1e-4..1e7).contains(&size) {
        format!("{v:e}")
    } else {
        format!("{v}")
    }
}

/// A field for a number that can be left empty. Gives the new value when
/// it is left changed; what is not a number is dropped.
pub fn number(
    ui: &mut egui::Ui,
    name: &str,
    value: Option<f64>,
    hint: &str,
    width: f32,
) -> Option<Option<f64>> {
    let id = egui::Id::unique(("field", name));
    let shown = value.map(plain).unwrap_or_default();
    let mut text = draft(ui, id).unwrap_or_else(|| shown.clone());
    let sound = text.trim().is_empty() || read(&text).is_some();
    let mut edit = egui::TextEdit::singleline(&mut text).id(id).hint_text(hint);
    if !sound {
        edit = edit.text_color(Tone::Bad.on(ui));
    }
    let r = edged(ui, edit, width);
    let left = settle(ui, id, &r, &text);
    let _ = r.accessible_name(name);
    let left = left.filter(|t| t.trim() != shown)?;
    if left.trim().is_empty() {
        return Some(None);
    }
    read(&left).map(Some)
}

fn read(text: &str) -> Option<f64> {
    text.trim().parse().ok().filter(|v: &f64| v.is_finite())
}

/// A field that always has a number.
pub fn value(ui: &mut egui::Ui, name: &str, value: f64, width: f32) -> Option<f64> {
    number(ui, name, Some(value), "", width).flatten()
}

/// Two fields for a range, `lo` to `hi`; a range needs both.
pub fn range(
    ui: &mut egui::Ui,
    name: &str,
    value: Option<(f64, f64)>,
) -> Option<Option<(f64, f64)>> {
    let half = egui::Id::unique(("half range", name));
    // One end typed and the other not yet.
    let waiting: (Option<f64>, Option<f64>) = ui.data(|d| d.get_temp(half)).unwrap_or_default();
    let (lo, hi) = match value {
        Some((lo, hi)) => (Some(lo), Some(hi)),
        None => waiting,
    };
    let new_lo = number(ui, &format!("{name} from"), lo, "from", 46.0);
    let new_hi = number(ui, &format!("{name} to"), hi, "to", 46.0);
    if new_lo.is_none() && new_hi.is_none() {
        return None;
    }
    let ends = (new_lo.unwrap_or(lo), new_hi.unwrap_or(hi));
    match ends {
        (Some(lo), Some(hi)) => {
            ui.data_mut(|d| d.remove::<(Option<f64>, Option<f64>)>(half));
            Some(Some((lo.min(hi), lo.max(hi))))
        }
        _ => {
            ui.data_mut(|d| d.insert_temp(half, ends));
            value.map(|_| None)
        }
    }
}

/// A field of several lines. Gives the new text with every change.
pub fn lines(ui: &mut egui::Ui, name: &str, value: &str, rows: usize) -> Option<String> {
    let id = egui::Id::unique(("field", name));
    let mut text = draft(ui, id).unwrap_or_else(|| value.to_owned());
    let line = ui.visuals().widgets.noninteractive.bg_stroke;
    let edit = egui::TextEdit::multiline(&mut text)
        .id(id)
        .code_editor()
        .desired_width(f32::INFINITY)
        .desired_rows(rows);
    let r = ui.scope(|ui| {
        ui.visuals_mut().widgets.inactive.bg_stroke = line;
        ui.add(edit)
    });
    let r = r.inner;
    let changed = r.changed();
    let _ = settle(ui, id, &r, &text);
    let _ = r.accessible_name(name);
    changed.then_some(text)
}

/// Puts text into a field of several lines, where its cursor is or else
/// at the end, and gives the whole.
#[must_use]
pub fn put(ui: &egui::Ui, name: &str, value: &str, piece: &str) -> String {
    let id = egui::Id::unique(("field", name));
    let state = egui::TextEdit::load_state(ui.ctx(), id);
    let cursor = state.and_then(|s| s.cursor.char_range());
    let at = cursor.map(|c| c.primary.index);
    let byte = at.and_then(|at| value.char_indices().nth(at.into()).map(|(b, _)| b));
    let byte = byte.unwrap_or(value.len());
    ui.data_mut(|d| d.remove::<String>(id));
    format!("{}{piece}{}", &value[..byte], &value[byte..])
}

/// Conditions, one to a line. Gives them with every change.
pub fn conditions(ui: &mut egui::Ui, name: &str, value: &[String]) -> Option<Vec<String>> {
    let text = lines(ui, name, &value.join("\n"), value.len().max(1))?;
    let full = text.lines().map(str::trim).filter(|l| !l.is_empty());
    Some(full.map(str::to_owned).collect())
}

/// The lines of an edit, as the editor takes them.
#[must_use]
pub fn borrowed(lines: &[String]) -> Vec<&str> {
    lines.iter().map(String::as_str).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contrast ratio of WCAG 2.
    fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
        let light = |c: egui::Color32| {
            let c = egui::Rgba::from(c);
            0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b() + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn every_tone_can_be_read_in_both_themes() {
        for (dark, visuals) in [
            (true, egui::Visuals::dark()),
            (false, egui::Visuals::light()),
        ] {
            for tone in [Tone::Good, Tone::Bad, Tone::Look] {
                let ratio = contrast(tone.color(dark), visuals.panel_fill);
                assert!(ratio >= 4.5, "{tone:?}, dark {dark}: {ratio}");
            }
        }
    }
}

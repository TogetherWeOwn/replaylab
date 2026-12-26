use crate::data::{Decision, Frame, Label, Project};
use anyhow::{Result, ensure};
use eframe::egui::{
    self, Color32, Context, Key, PointerButton, Pos2, Rect, Sense, Stroke, TextureHandle,
    TextureOptions, Ui, Vec2, pos2, vec2,
};
use rfd::FileDialog;
use std::path::{Path, PathBuf};

const MINT: Color32 = Color32::from_rgb(99, 229, 187);
const GOLD: Color32 = Color32::from_rgb(255, 202, 97);

pub fn gui(start: Option<PathBuf>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1320., 820.])
            .with_min_inner_size([980., 600.]),
        ..Default::default()
    };
    eframe::run_native(
        "ReplayLab · Annotate",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            cc.egui_ctx.style_mut(|s| {
                s.spacing.item_spacing = vec2(7., 6.);
                s.spacing.button_padding = vec2(9., 5.);
                s.visuals.selection.bg_fill = Color32::from_rgb(24, 94, 83);
            });
            let mut app = App::default();
            if let Some(path) = start {
                app.open(&path);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[derive(Default)]
struct App {
    cloud: crate::cloud_gui::Panel,
    editor: Option<Editor>,
    message: String,
}

struct Editor {
    project: Project,
    active: Option<String>,
    search: String,
    custom: String,
    focused: Option<usize>,
    boxes_visible: bool,
    dirty: bool,
    photo: Option<Result<Photo>>,
    view: View,
}

struct Photo {
    texture: TextureHandle,
    dims: Vec2,
    hint: Option<String>,
}

impl Photo {
    fn load(ctx: &Context, path: &Path) -> Result<Self> {
        let image = image::open(path)?;
        let dims = vec2(image.width() as f32, image.height() as f32);
        let max_side = ctx.input(|i| i.max_texture_side) as u32;
        let pixels = if image.width().max(image.height()) > max_side {
            image.thumbnail(max_side, max_side)
        } else {
            image
        }
        .into_rgba8();
        let size = [pixels.width() as usize, pixels.height() as usize];
        let image = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
        Ok(Self {
            dims,
            texture: ctx.load_texture("replay", image, TextureOptions::NEAREST),
            hint: crate::events::review_hint(path)?,
        })
    }
}

impl App {
    fn open(&mut self, path: &Path) {
        match Editor::open(path) {
            Ok(editor) => {
                self.message.clear();
                self.editor = Some(editor);
            }
            Err(err) => self.message = format!("Could not open {}. {err:#}", path.display()),
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.cloud.show(ctx);
        egui::TopBottomPanel::top("tools").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("ReplayLab");
                ui.colored_label(MINT, "ANNOTATE");
                if ui.button("Platform…").clicked() {
                    self.cloud.open = true;
                }
                ui.separator();
                let dirty = self.editor.as_ref().is_some_and(|e| e.dirty);
                if ui
                    .add_enabled(!dirty, egui::Button::new("Open folder…"))
                    .clicked()
                    && let Some(path) = FileDialog::new().pick_folder()
                {
                    self.open(&path);
                }
                if let Some(editor) = &mut self.editor {
                    editor.toolbar(ui, &mut self.message);
                }
            });
            if !self.message.is_empty() {
                ui.colored_label(GOLD, &self.message);
            }
        });
        if let Some(editor) = &mut self.editor {
            editor.frame(ctx, &mut self.message);
        } else {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.32);
                    ui.heading("Choose the images to annotate");
                    ui.label("Open a ReplayLab job, dataset or folder of clean images.");
                    ui.label("Select your entities, draw boxes and confirm complete frames.");
                    if ui.button("Choose folder…").clicked()
                        && let Some(path) = FileDialog::new().pick_folder()
                    {
                        self.open(&path);
                    }
                });
            });
        }
    }
}

impl Editor {
    fn open(path: &Path) -> Result<Self> {
        let mut current = None;
        for folder in crate::coverage::review_folders(path)? {
            let mut review = Project::open(&folder)?;
            if let Some(index) = review.frames.iter().position(Frame::pending) {
                if !review.frames[review.current].pending() {
                    review.current = index;
                }
                current = Some(review);
                break;
            }
        }
        let project = match current {
            Some(project) => project,
            None if crate::coverage::has_pending(path)? => {
                anyhow::bail!("Resume collection to apply saved reviews")
            }
            None => Project::open(path)?,
        };
        ensure!(project.current < project.frames.len(), "No image available");
        Ok(Self {
            active: project.selected.get("soul_ready").cloned(),
            project,
            search: String::new(),
            custom: String::new(),
            focused: None,
            boxes_visible: true,
            dirty: false,
            photo: None,
            view: View::default(),
        })
    }

    fn toolbar(&mut self, ui: &mut Ui, message: &mut String) {
        let n = self.project.frames.len();
        let reviewed = self.project.frames.iter().filter(|f| f.confirmed).count();
        let mut target = self.project.current + 1;
        if ui
            .add_enabled(target > 1, egui::Button::new("Prev"))
            .clicked()
        {
            target -= 1;
        }
        ui.add(egui::DragValue::new(&mut target).range(1..=n));
        ui.label(format!("/ {n}"));
        if ui
            .add_enabled(target < n, egui::Button::new("Next"))
            .clicked()
        {
            target += 1;
        }
        self.goto(target - 1);
        ui.separator();
        ui.label(format!("{reviewed} confirmed"))
            .on_hover_text(self.project.root.display().to_string());
        if self.dirty && ui.button("Retry save").clicked() {
            self.flush(message);
        }
        if ui
            .add_enabled(
                reviewed > 0 && !self.dirty,
                egui::Button::new("Export YOLO…"),
            )
            .on_hover_text("Choose a new folder for the confirmed frames")
            .clicked()
            && let Some(path) = FileDialog::new()
                .set_title("Choose a name for a new dataset folder")
                .set_file_name("Reviewed")
                .save_file()
        {
            *message = match self.project.export(&path) {
                Ok(count) => format!("Exported {count} frames to {}", path.display()),
                Err(err) => format!("Export failed. {err:#}"),
            };
        }
        if ui
            .add_enabled(
                reviewed > 0 && !self.dirty,
                egui::Button::new("Ultralytics ZIP…"),
            )
            .on_hover_text("Package confirmed frames only")
            .clicked()
            && let Some(path) = FileDialog::new()
                .set_title("Ultralytics Platform training dataset")
                .set_file_name("Reviewed.zip")
                .save_file()
        {
            *message = match package_review(&self.project, &path) {
                Ok(n) => format!("Saved {n} confirmed frames to {}", path.display()),
                Err(e) => format!("ZIP failed. {e:#}"),
            };
        }
    }

    fn flush(&mut self, message: &mut String) {
        match self.project.save() {
            Ok(()) => {
                self.dirty = false;
                message.clear();
            }
            Err(e) => {
                self.dirty = true;
                *message = format!("Changes not saved. {e:#}");
            }
        }
    }

    fn goto(&mut self, index: usize) {
        if index != self.project.current {
            self.project.current = index;
            self.photo = None;
            self.focused = None;
            self.view = View::default();
            self.dirty = true;
        }
    }

    fn changed(&mut self) {
        self.project.frames[self.project.current].decide(Decision::Pending);
        self.dirty = true;
    }

    fn entities(&mut self, ui: &mut Ui, message: &mut String) {
        let p = &mut self.project;
        ui.heading("Run entities");
        ui.label("Check to include. Click a name to draw.");
        ui.small("Changing the list resets frame confirmations.");
        ui.horizontal(|ui| {
            ui.label(format!("{} / {}", p.selected.len(), p.classes.len()));
            if ui.button("All").clicked() {
                p.selected = p.classes.iter().map(|c| c.key.clone()).collect();
                self.dirty = true;
            }
            if ui.button("None").clicked() {
                p.selected.clear();
                self.dirty = true;
            }
        });
        if ui
            .button("Toggle shootable")
            .on_hover_text("Add or remove all gun targets without changing other choices")
            .clicked()
        {
            let mut keys: Vec<_> = p.selected.iter().cloned().collect();
            crate::targets::toggle_bullets(&mut keys);
            p.selected = keys.into_iter().collect();
            self.dirty = true;
        }
        let reset = ui
            .add(
                egui::TextEdit::singleline(&mut self.search).hint_text("Search name, group or key"),
            )
            .changed();
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.custom)
                    .desired_width(140.)
                    .hint_text("Custom class key"),
            );
            if ui.button("Add").clicked() {
                let key = self.custom.trim();
                match p.add_class(key) {
                    Ok(()) => {
                        p.selected.insert(key.to_string());
                        self.active = Some(key.to_string());
                        self.custom.clear();
                        self.search.clear();
                        self.dirty = true;
                    }
                    Err(e) => *message = format!("{e:#}"),
                }
            }
        });
        let query = self.search.trim().to_ascii_lowercase();
        let shown: Vec<_> = p
            .classes
            .iter()
            .filter(|c| {
                query.is_empty()
                    || c.key.contains(&query)
                    || c.group.to_ascii_lowercase().contains(&query)
                    || crate::targets::label(&c.key, &c.name)
                        .to_ascii_lowercase()
                        .contains(&query)
            })
            .collect();
        let mut scroll = egui::ScrollArea::vertical();
        if reset {
            scroll = scroll.vertical_scroll_offset(0.);
        }
        scroll.show_rows(
            ui,
            ui.spacing().interact_size.y,
            shown.len(),
            |ui, range| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                for c in &shown[range] {
                    let label = crate::targets::label(&c.key, &c.name);
                    ui.push_id(&c.key, |ui| {
                        ui.horizontal(|ui| {
                            let mut checked = p.selected.contains(&c.key);
                            if ui.checkbox(&mut checked, "").changed() {
                                if checked {
                                    p.selected.insert(c.key.clone());
                                    self.active = Some(c.key.clone());
                                    self.boxes_visible = true;
                                } else {
                                    p.selected.remove(&c.key);
                                }
                                self.dirty = true;
                            }
                            if ui
                                .selectable_label(self.active.as_ref() == Some(&c.key), &label)
                                .on_hover_text(format!("{} · {label}\n{}", c.group, c.key))
                                .clicked()
                            {
                                self.dirty |= p.selected.insert(c.key.clone());
                                self.active = Some(c.key.clone());
                                self.boxes_visible = true;
                            }
                        });
                    });
                }
            },
        );
    }

    fn frame(&mut self, ctx: &Context, message: &mut String) {
        let old = self.project.selected.clone();
        egui::SidePanel::left("entities")
            .default_width(243.)
            .width_range(218.0..=330.0)
            .show(ctx, |ui| self.entities(ui, message));
        if old != self.project.selected {
            for frame in &mut self.project.frames {
                frame.decide(Decision::Pending);
            }
            self.focused = None;
            self.view.start = None;
            self.dirty = true;
        }
        if !self
            .active
            .as_ref()
            .is_some_and(|key| self.project.selected.contains(key))
        {
            self.active = self
                .project
                .classes
                .iter()
                .find(|c| self.project.selected.contains(&c.key))
                .map(|c| c.key.clone());
        }
        if !ctx.wants_keyboard_input() {
            if ctx.input(|i| i.key_pressed(Key::ArrowRight)) {
                self.goto((self.project.current + 1).min(self.project.frames.len() - 1));
            } else if ctx.input(|i| i.key_pressed(Key::ArrowLeft)) {
                self.goto(self.project.current.saturating_sub(1));
            }
        }
        let index = self.project.current;
        let path = &self.project.frames[index].path;
        self.photo.get_or_insert_with(|| Photo::load(ctx, path));
        egui::SidePanel::right("frame")
            .default_width(226.)
            .width_range(210.0..=310.0)
            .show(ctx, |ui| self.details(ui, message));
        egui::CentralPanel::default().show(ctx, |ui| self.canvas(ui));
        if self.dirty {
            self.flush(message);
        }
    }

    fn details(&mut self, ui: &mut Ui, message: &mut String) {
        let p = &mut self.project;
        let f = &p.frames[p.current];
        let split = f.split.clone();
        ui.heading("Frame review");
        ui.colored_label(
            if f.confirmed { MINT } else { GOLD },
            match f.decision() {
                Decision::Confirmed => "Confirmed",
                Decision::Pending => "Awaiting review",
                Decision::Excluded => "Excluded from the dataset",
            },
        );
        let locked = p.split_locked();
        ui.add_enabled_ui(!locked, |ui| {
            ui.horizontal(|ui| {
                ui.label("Split");
                for s in ["train", "val", "test"] {
                    if ui
                        .selectable_label(split == s, s)
                        .on_hover_text("Move this entire match")
                        .clicked()
                    {
                        p.set_split(s);
                        self.dirty = true;
                    }
                }
            })
        });
        if locked {
            ui.label("Match split pinned by the event job.");
        }
        ui.separator();
        ui.label("Orbs need an open shell. Leave out glow and trails. Include only damageable Deadheads.");
        let loaded = matches!(self.photo, Some(Ok(_)));
        if ui
            .add_enabled(loaded, egui::Button::new("Suggest from replay"))
            .clicked()
        {
            match p.suggest() {
                Ok(n) => {
                    if n > 0 {
                        self.focused = None;
                        self.boxes_visible = true;
                        self.changed();
                        self.flush(message);
                    }
                    if !self.dirty {
                        *message =
                            format!("{n} new suggestions. Check all boxes before confirming.");
                    }
                }
                Err(e) => *message = format!("{e:#}"),
            }
        }
        let p = &mut self.project;
        let i = p.current;
        let f = &mut p.frames[i];
        let visible = f
            .boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| p.selected.contains(&b.key))
            .collect::<Vec<_>>();
        let has_boxes = !visible.is_empty();
        ui.label("Confirm only after checking every selected visible entity.");
        if ui
            .add_enabled(
                loaded && !p.selected.is_empty() && self.boxes_visible,
                egui::Button::new(if has_boxes {
                    "Confirm frame and next"
                } else {
                    "Confirm empty and next"
                })
                .fill(Color32::from_rgb(20, 103, 84)),
            )
            .clicked()
        {
            f.decide(Decision::Confirmed);
            self.dirty = true;
            self.goto((i + 1).min(self.project.frames.len() - 1));
            return;
        }
        if ui.button("Exclude and next").clicked() {
            f.decide(Decision::Excluded);
            self.dirty = true;
            self.goto((i + 1).min(self.project.frames.len() - 1));
            return;
        }
        ui.separator();
        let mut remove = None;
        ui.horizontal(|ui| {
            ui.strong(format!("Boxes · {}", visible.len()));
            let deleting = ui
                .add_enabled(self.focused.is_some(), egui::Button::new("Delete"))
                .clicked();
            if deleting
                || (!ui.ctx().wants_keyboard_input() && ui.input(|k| k.key_pressed(Key::Delete)))
            {
                remove = self.focused.take();
            }
        });
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (j, b) in visible {
                let [l, t, r, d] = b.bbox;
                let label = format!(
                    "{} · {} × {}",
                    b.key,
                    r.saturating_sub(l),
                    d.saturating_sub(t)
                );
                if ui
                    .selectable_label(self.focused == Some(j), label)
                    .on_hover_text(format!(
                        "{} · left {l}, top {t}, right {r}, bottom {d}",
                        b.source
                    ))
                    .clicked()
                {
                    self.focused = Some(j);
                    self.boxes_visible = true;
                }
            }
        });
        if let Some(selected) = remove {
            f.boxes.remove(selected);
            self.changed();
        }
    }

    fn canvas(&mut self, ui: &mut Ui) {
        let frame = &self.project.frames[self.project.current];
        let filename = frame.path.file_name().unwrap_or_default().to_string_lossy();
        ui.label(egui::RichText::new(filename).monospace())
            .on_hover_text(frame.path.display().to_string());
        let Some(photo) = &self.photo else {
            ui.ctx().request_repaint();
            return;
        };
        let photo = match photo {
            Ok(p) => p,
            Err(e) => {
                ui.colored_label(GOLD, format!("Could not load frame. {e:#}"));
                return;
            }
        };
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.boxes_visible, "Boxes");
            if ui.button("Fit").clicked() {
                self.view = View::default();
            }
            ui.label(format!("{:.0}% of fit", self.view.zoom * 100.));
            if let Some(key) = &self.active {
                ui.colored_label(MINT, format!("Draw {key}"));
            } else {
                ui.colored_label(GOLD, "Choose an entity");
            }
        });
        if let Some(hint) = &photo.hint {
            ui.colored_label(GOLD, hint);
        }
        ui.small("Drag to draw. Click a box to select. Scroll to zoom. Right-drag to pan.");
        let size = ui.available_size();
        if size.x < 1. || size.y < 1. {
            return;
        }
        let (response, painter) = ui.allocate_painter(size, Sense::click_and_drag());
        let area = response.rect;
        painter.rect_filled(area, 3., Color32::from_rgb(13, 17, 21));
        let dims = photo.dims;
        let fit = (size / dims).min_elem();
        let cursor = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos());
        if response.hovered() && self.view.start.is_none() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if let Some(pos) = cursor {
                self.view.zoom_at(pos - area.center(), scroll);
            }
        }
        if response.dragged_by(PointerButton::Secondary) {
            self.view.pan += response.drag_delta();
        }
        let scaled = dims * fit * self.view.zoom;
        let limit = ((scaled - size) * 0.5).max(Vec2::ZERO);
        self.view.pan = self.view.pan.clamp(-limit, limit);
        let image = Rect::from_center_size(area.center() + self.view.pan, scaled);
        painter.image(
            photo.texture.id(),
            image,
            Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
            Color32::WHITE,
        );
        if !self.boxes_visible {
            self.view.start = None;
            return;
        }
        let to_screen = |x: u32, y: u32| image.min + scaled * (vec2(x as f32, y as f32) / dims);
        let bounds = |b: &Label| {
            let [l, t, r, d] = b.bbox;
            Rect::from_min_max(to_screen(l, t), to_screen(r, d))
        };
        let targets = frame
            .boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| self.project.selected.contains(&b.key));
        if response.clicked() {
            self.focused = targets
                .clone()
                .filter(|(_, b)| cursor.is_some_and(|p| bounds(b).contains(p)))
                .min_by(|(_, a), (_, b)| bounds(a).area().total_cmp(&bounds(b).area()))
                .map(|(i, _)| i);
        }
        for (i, b) in targets {
            let rect = bounds(b);
            let selected = self.focused == Some(i);
            let color = if selected { GOLD } else { MINT };
            painter.rect_stroke(
                rect,
                0.,
                Stroke::new(if selected { 3. } else { 1.5_f32 }, color),
                egui::StrokeKind::Inside,
            );
            if selected || cursor.is_some_and(|p| rect.contains(p)) {
                let pos = pos2(
                    rect.min.x.max(area.min.x),
                    (rect.min.y - 22.).max(area.min.y),
                );
                let font = egui::FontId::proportional(14.);
                let galley = painter.layout_no_wrap(b.key.clone(), font, Color32::BLACK);
                painter.rect_filled(
                    Rect::from_min_size(pos, galley.size() + vec2(8., 4.)),
                    2.,
                    color,
                );
                painter.galley(pos + vec2(4., 2.), galley, Color32::BLACK);
            }
        }
        if response.drag_started_by(PointerButton::Primary) && self.active.is_some() {
            self.view.start = ui
                .input(|i| i.pointer.press_origin())
                .filter(|p| image.contains(*p));
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            self.view.start = None;
        }
        if let (Some(a), Some(b)) = (self.view.start, cursor) {
            let drag = Rect::from_two_pos(a, image.clamp(b));
            painter.rect_stroke(
                drag,
                0.,
                Stroke::new(1.5_f32, GOLD),
                egui::StrokeKind::Inside,
            );
            if response.drag_stopped_by(PointerButton::Primary)
                && let Some(bbox) = image_box(drag, image, dims)
                && let Some(key) = &self.active
            {
                let labels = &mut self.project.frames[self.project.current].boxes;
                if !labels.iter().any(|b| b.key == *key && b.bbox == bbox) {
                    self.focused = Some(labels.len());
                    labels.push(Label {
                        key: key.clone(),
                        bbox,
                        original_xywh: None,
                        source: "manual".into(),
                    });
                    self.changed();
                }
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.view.start = None;
        }
    }
}

struct View {
    zoom: f32,
    pan: Vec2,
    start: Option<Pos2>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: 1.,
            pan: Vec2::ZERO,
            start: None,
        }
    }
}

impl View {
    fn zoom_at(&mut self, offset: Vec2, scroll: f32) {
        let new = (self.zoom * (scroll * 0.005).exp()).clamp(1., 32.);
        self.pan = offset - (offset - self.pan) * (new / self.zoom);
        self.zoom = new;
    }
}

fn image_box(drag: Rect, image: Rect, dims: Vec2) -> Option<[u32; 4]> {
    let point = |p| (image.clamp(p) - image.min) / image.size() * dims;
    let a = point(drag.min).round();
    let b = point(drag.max).round();
    (a.x < b.x && a.y < b.y).then_some([a.x as u32, a.y as u32, b.x as u32, b.y as u32])
}

fn package_review(project: &Project, path: &Path) -> Result<usize> {
    let tmp = tempfile::tempdir()?;
    let output = tmp.path().join("review");
    project.export(&output)?;
    crate::platform::package(&output, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backwards_drag_reaches_bottom_edge_and_stops_at_right_edge() {
        let image = Rect::from_min_size(pos2(40., 100.), vec2(640., 360.));
        let drag = Rect::from_two_pos(pos2(710., 460.), pos2(350., 280.));
        assert_eq!(
            image_box(drag, image, vec2(1280., 720.)),
            Some([620, 360, 1280, 720])
        );
    }

    #[test]
    fn reject_empty_subpixel_drag() {
        let image = Rect::from_min_size(Pos2::ZERO, vec2(1280., 1280.));
        let drag = Rect::from_min_size(Pos2::ZERO, vec2(1., 20.));
        assert!(image_box(drag, image, vec2(320., 320.)).is_none());
    }

    #[test]
    fn drag_confirm_reopen_and_reset_on_entity_change() -> Result<()> {
        use egui::{Event, Modifiers, RawInput};
        use std::collections::BTreeMap;

        let dir = tempfile::tempdir()?;
        image::RgbImage::new(2400, 900).save(dir.path().join("test.png"))?;
        let mut editor = Editor::open(dir.path())?;
        let ctx = Context::default();
        let mut message = String::new();
        let mut draw = |events: Vec<Event>| {
            let input = RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1250., 720.))),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| editor.frame(ctx, &mut message));
            output
                .shapes
                .into_iter()
                .filter_map(|s| {
                    let egui::Shape::Text(t) = s.shape else {
                        return None;
                    };
                    Some((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.))
                })
                .collect::<BTreeMap<_, _>>()
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::default(),
        };
        draw(vec![]);
        draw(vec![]);
        let start = pos2(525., 320.);
        let end = pos2(700., 425.);
        draw(vec![Event::PointerMoved(start), button(start, true)]);
        draw(vec![Event::PointerMoved(end)]);
        draw(vec![button(end, false)]);
        let confirm = draw(vec![])["Confirm frame and next"];
        draw(vec![Event::PointerMoved(confirm), button(confirm, true)]);
        draw(vec![button(confirm, false)]);
        let saved = Project::open(dir.path())?;
        assert!(saved.frames[0].confirmed);
        assert_eq!(saved.frames[0].boxes.len(), 1);
        assert_eq!(saved.frames[0].boxes[0].key, "soul_ready");
        let none = draw(vec![])["None"];
        draw(vec![Event::PointerMoved(none), button(none, true)]);
        draw(vec![button(none, false)]);
        let reset = Project::open(dir.path())?;
        assert!(!reset.frames[0].confirmed);
        assert!(reset.selected.is_empty());
        assert_eq!(reset.frames[0].boxes.len(), 1);
        Ok(())
    }
}

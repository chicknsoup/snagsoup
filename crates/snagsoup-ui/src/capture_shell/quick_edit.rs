//! Lightshot-style Quick Editing state & `snagsoup-canvas` compositor bridge for the Capture Overlay.
//!
//! All coordinates are stored in selection-local physical pixels (`(0, 0)` = top-left of selection)
//! so annotations can be previewed 1:1 on the overlay, flattened for instant Copy/Save As, or handed
//! off as editable [`CaptureObject`]s when opening the full SnagSoup Editor.

use snagsoup_canvas::{SceneCompositor, TiledBitmap};
use snagsoup_model::{
    CaptureObject, ColorRgba, PointF, RichTextSpan, RichTextStyle, SnagxPage, ToolMode,
    encode_rtf_base64, generate_rtf,
};

/// Drawing tools shown on the vertical Lightshot-style Quick Edit toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuickEditTool {
    Pen,
    Line,
    Arrow,
    Rectangle,
    Highlighter,
    Text,
    Blur,
}

impl QuickEditTool {
    pub const ALL: &'static [Self] = &[
        Self::Pen,
        Self::Line,
        Self::Arrow,
        Self::Rectangle,
        Self::Highlighter,
        Self::Text,
        Self::Blur,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pen => "Pen",
            Self::Line => "Line",
            Self::Arrow => "Arrow",
            Self::Rectangle => "Rectangle",
            Self::Highlighter => "Highlighter",
            Self::Text => "Text",
            Self::Blur => "Blur / Pixelate",
        }
    }
}

/// Curated Lightshot-style color swatches `(u32 RGB hex, ColorRgba)`.
pub const QUICK_EDIT_COLORS: &[(u32, ColorRgba)] = &[
    (0xE11D48, ColorRgba::rgb(225, 29, 72)),   // Red (default)
    (0xF97316, ColorRgba::rgb(249, 115, 22)),  // Orange
    (0xFACC15, ColorRgba::rgb(250, 204, 21)),  // Yellow
    (0x22C55E, ColorRgba::rgb(34, 197, 94)),   // Green
    (0x06B6D4, ColorRgba::rgb(6, 182, 212)),   // Cyan
    (0x3B82F6, ColorRgba::rgb(59, 130, 246)),  // Blue
    (0xA855F7, ColorRgba::rgb(168, 85, 247)),  // Purple
    (0xEC4899, ColorRgba::rgb(236, 72, 153)),  // Pink
    (0xFFFFFF, ColorRgba::rgb(255, 255, 255)), // White
    (0x111827, ColorRgba::rgb(17, 24, 39)),    // Black
];

/// Preset stroke thickness options `(label, stroke_width_px)`.
pub const QUICK_EDIT_STROKE_PRESETS: &[(&str, f64)] =
    &[("S", 2.0), ("M", 4.0), ("L", 7.0), ("XL", 12.0)];

/// Inline text input session active inside the selection rectangle.
#[derive(Debug, Clone)]
pub struct QuickTextInput {
    pub origin: PointF,
    pub text: String,
    pub color: ColorRgba,
    pub font_size: f64,
}

/// Pure, testable state for Lightshot-style quick annotations on `SelectionOverlayView`.
#[derive(Debug, Clone)]
pub struct QuickEditState {
    pub active_tool: Option<QuickEditTool>,
    pub color: ColorRgba,
    pub stroke_width: f64,
    pub color_picker_open: bool,
    pub objects: Vec<CaptureObject>,
    pub in_progress: Option<CaptureObject>,
    pub editing_text: Option<QuickTextInput>,
    next_id: u64,
}

impl Default for QuickEditState {
    fn default() -> Self {
        Self {
            active_tool: None,
            color: QUICK_EDIT_COLORS[0].1,
            stroke_width: 4.0,
            color_picker_open: false,
            objects: Vec::new(),
            in_progress: None,
            editing_text: None,
            next_id: 1,
        }
    }
}

impl QuickEditState {
    /// Returns `true` when the user has selected a drawing tool or created any annotations
    /// (used to auto-hide Video & Scrolling buttons on the bottom toolbar).
    pub fn is_engaged(&self) -> bool {
        self.active_tool.is_some()
            || !self.objects.is_empty()
            || self.in_progress.is_some()
            || self.editing_text.is_some()
    }

    /// Returns `true` if there is any annotation or active text to render.
    pub fn has_visuals(&self) -> bool {
        !self.objects.is_empty()
            || self.in_progress.is_some()
            || self
                .editing_text
                .as_ref()
                .is_some_and(|t| !t.text.is_empty())
    }

    pub fn color_rgb_u32(&self) -> u32 {
        ((self.color.r as u32) << 16) | ((self.color.g as u32) << 8) | (self.color.b as u32)
    }

    pub fn can_undo(&self) -> bool {
        self.editing_text.is_some() || !self.objects.is_empty()
    }

    /// Toggle or switch the active quick-edit tool, committing any pending inline text first.
    pub fn toggle_tool(&mut self, tool: QuickEditTool) {
        self.commit_text();
        self.in_progress = None;
        self.color_picker_open = false;
        if self.active_tool == Some(tool) {
            self.active_tool = None;
        } else {
            self.active_tool = Some(tool);
        }
    }

    /// Adjust stroke thickness smoothly (e.g. via mouse wheel).
    pub fn adjust_stroke_width(&mut self, delta: f64) {
        self.stroke_width = (self.stroke_width + delta).clamp(2.0, 24.0);
    }

    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("quick-{prefix}-{id}")
    }

    /// Begin a new stroke or text box at selection-local physical point `pt`.
    /// Returns `true` if the event was consumed by an active quick-edit tool.
    pub fn begin_at(&mut self, pt: PointF) -> bool {
        self.color_picker_open = false;
        let Some(tool) = self.active_tool else {
            return false;
        };

        if tool == QuickEditTool::Text {
            self.commit_text();
            let font_size = (self.stroke_width * 4.0 + 8.0).clamp(16.0, 48.0);
            self.editing_text = Some(QuickTextInput {
                origin: pt,
                text: String::new(),
                color: self.color,
                font_size,
            });
            return true;
        }

        self.commit_text();
        let obj = match tool {
            QuickEditTool::Pen => CaptureObject {
                object_id: Some(self.alloc_id("pen")),
                tool_mode: Some(ToolMode::Pen),
                points_array: Some(vec![pt]),
                foreground_color: Some(self.color),
                stroke_width: Some(self.stroke_width),
                opacity: Some(100.0),
                ..CaptureObject::default()
            },
            QuickEditTool::Highlighter => CaptureObject {
                object_id: Some(self.alloc_id("hl")),
                tool_mode: Some(ToolMode::Highlighter),
                points_array: Some(vec![pt]),
                foreground_color: Some(self.color),
                stroke_width: Some((self.stroke_width * 4.5).clamp(14.0, 48.0)),
                opacity: Some(45.0),
                ..CaptureObject::default()
            },
            QuickEditTool::Line => CaptureObject {
                object_id: Some(self.alloc_id("line")),
                tool_mode: Some(ToolMode::Line),
                start_point: Some(pt),
                end_point: Some(pt),
                foreground_color: Some(self.color),
                stroke_width: Some(self.stroke_width),
                opacity: Some(100.0),
                ..CaptureObject::default()
            },
            QuickEditTool::Arrow => CaptureObject {
                object_id: Some(self.alloc_id("arrow")),
                tool_mode: Some(ToolMode::Arrow),
                start_point: Some(pt),
                end_point: Some(pt),
                foreground_color: Some(self.color),
                stroke_width: Some(self.stroke_width),
                opacity: Some(100.0),
                ..CaptureObject::default()
            },
            QuickEditTool::Rectangle => CaptureObject {
                object_id: Some(self.alloc_id("rect")),
                tool_mode: Some(ToolMode::Shape),
                tool_shape: Some("Rectangle".to_string()),
                start_point: Some(pt),
                end_point: Some(pt),
                foreground_color: Some(self.color),
                background_color: Some(ColorRgba::TRANSPARENT),
                stroke_width: Some(self.stroke_width),
                opacity: Some(100.0),
                ..CaptureObject::default()
            },
            QuickEditTool::Blur => {
                let mut obj = CaptureObject {
                    object_id: Some(self.alloc_id("blur")),
                    tool_mode: Some(ToolMode::Blur),
                    start_point: Some(pt),
                    end_point: Some(pt),
                    opacity: Some(100.0),
                    ..CaptureObject::default()
                };
                obj.extra
                    .insert("BlurType".to_string(), serde_json::json!(1));
                obj.extra
                    .insert("BlurIntensity".to_string(), serde_json::json!(20.0));
                obj
            }
            QuickEditTool::Text => unreachable!(),
        };
        self.in_progress = Some(obj);
        true
    }

    /// Update the active drag stroke at selection-local physical point `pt`.
    pub fn update_drag(&mut self, pt: PointF) -> bool {
        let Some(ref mut obj) = self.in_progress else {
            return false;
        };
        match obj.tool_mode {
            Some(ToolMode::Pen) | Some(ToolMode::Highlighter) => {
                if let Some(ref mut pts) = obj.points_array {
                    let should_push = pts
                        .last()
                        .map_or(true, |last| (last.x - pt.x).hypot(last.y - pt.y) >= 1.5);
                    if should_push {
                        pts.push(pt);
                    }
                }
            }
            _ => {
                obj.end_point = Some(pt);
            }
        }
        true
    }

    /// Finish the active drag stroke and push it to `objects` if non-degenerate.
    pub fn finish_drag(&mut self) -> bool {
        let Some(mut obj) = self.in_progress.take() else {
            return false;
        };
        let valid = match obj.tool_mode {
            Some(ToolMode::Pen) | Some(ToolMode::Highlighter) => {
                if let Some(ref mut pts) = obj.points_array {
                    if pts.len() == 1 {
                        // Single dot click -> tiny 1px segment so tiny-skia draws a round cap dot
                        let p = pts[0];
                        pts.push(PointF::new(p.x + 0.5, p.y + 0.5));
                    }
                    pts.len() >= 2
                } else {
                    false
                }
            }
            _ => match (obj.start_point, obj.end_point) {
                (Some(a), Some(b)) => (a.x - b.x).hypot(a.y - b.y) >= 3.0,
                _ => false,
            },
        };
        if valid {
            self.objects.push(obj);
        }
        true
    }

    pub fn push_text(&mut self, s: &str) -> bool {
        let Some(ref mut ed) = self.editing_text else {
            return false;
        };
        ed.text.push_str(s);
        true
    }

    pub fn backspace_text(&mut self) -> bool {
        let Some(ref mut ed) = self.editing_text else {
            return false;
        };
        ed.text.pop();
        true
    }

    /// Commit any active inline text input into `self.objects`.
    pub fn commit_text(&mut self) -> bool {
        let Some(ed) = self.editing_text.take() else {
            return false;
        };
        if ed.text.trim().is_empty() {
            return false;
        }
        let id = self.alloc_id("text");
        self.objects.push(build_text_object(&ed, id));
        true
    }

    pub fn cancel_text(&mut self) -> bool {
        self.editing_text.take().is_some()
    }

    /// Undo active text input or the last committed annotation.
    pub fn undo(&mut self) -> bool {
        if self.editing_text.take().is_some() {
            return true;
        }
        if self.in_progress.take().is_some() {
            return true;
        }
        self.objects.pop().is_some()
    }

    /// Reset all quick-edit state (e.g. on Redo Selection).
    pub fn clear(&mut self) {
        self.active_tool = None;
        self.color_picker_open = false;
        self.objects.clear();
        self.in_progress = None;
        self.editing_text = None;
    }

    /// Shift all selection-local annotations by `(dx, dy)` when the selection's top-left corner moves.
    pub fn shift_objects(&mut self, dx: f64, dy: f64) {
        if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
            return;
        }
        for obj in self.objects.iter_mut().chain(self.in_progress.iter_mut()) {
            if let Some(ref mut p) = obj.start_point {
                p.x += dx;
                p.y += dy;
            }
            if let Some(ref mut p) = obj.end_point {
                p.x += dx;
                p.y += dy;
            }
            if let Some(ref mut pts) = obj.points_array {
                for p in pts.iter_mut() {
                    p.x += dx;
                    p.y += dy;
                }
            }
        }
        if let Some(ref mut ed) = self.editing_text {
            ed.origin.x += dx;
            ed.origin.y += dy;
        }
    }

    /// Collect all committed + in-progress objects for live preview rendering.
    pub fn render_objects(&self) -> Vec<CaptureObject> {
        let mut out = self.objects.clone();
        if let Some(ref cur) = self.in_progress {
            out.push(cur.clone());
        }
        if let Some(ref ed) = self.editing_text {
            if !ed.text.is_empty() {
                out.push(build_text_object(ed, "quick-text-live".to_string()));
            }
        }
        out
    }

    /// Composite `base_bmp` + current quick annotations into straight-alpha RGBA8 `(w, h, rgba)`.
    pub fn render_preview_rgba(&self, base_bmp: &TiledBitmap) -> Option<(u32, u32, Vec<u8>)> {
        let w = base_bmp.width();
        let h = base_bmp.height();
        if w == 0 || h == 0 {
            return None;
        }
        let page = SnagxPage {
            capture_canvas_width: Some(w as f64),
            capture_canvas_height: Some(h as f64),
            capture_background_color: Some(ColorRgba::TRANSPARENT),
            capture_objects: self.render_objects(),
            ..SnagxPage::default()
        };
        SceneCompositor::new(&page, Some(base_bmp))
            .flatten_to_rgba()
            .ok()
    }

    /// Flatten `base_bmp` + optional `cursor_obj` + committed annotations into RGBA8 for Copy/Save As.
    pub fn flatten_final_rgba(
        &self,
        base_bmp: &TiledBitmap,
        cursor_obj: Option<&CaptureObject>,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let w = base_bmp.width();
        let h = base_bmp.height();
        if w == 0 || h == 0 {
            return None;
        }
        let mut objs = Vec::with_capacity(self.objects.len() + 1);
        if let Some(cur) = cursor_obj {
            objs.push(cur.clone());
        }
        objs.extend(self.objects.iter().cloned());
        if let Some(ref ed) = self.editing_text {
            if !ed.text.trim().is_empty() {
                objs.push(build_text_object(ed, "quick-text-final".to_string()));
            }
        }
        let page = SnagxPage {
            capture_canvas_width: Some(w as f64),
            capture_canvas_height: Some(h as f64),
            capture_background_color: Some(ColorRgba::WHITE),
            capture_objects: objs,
            ..SnagxPage::default()
        };
        SceneCompositor::new(&page, Some(base_bmp))
            .flatten_to_rgba()
            .ok()
    }
}

fn build_text_object(ed: &QuickTextInput, id: String) -> CaptureObject {
    let lines: Vec<&str> = ed.text.split('\n').collect();
    let max_chars = lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(1)
        .max(1);
    let est_w = (max_chars as f64 * ed.font_size * 0.65 + 24.0).max(80.0);
    let est_h = (lines.len() as f64 * ed.font_size * 1.35 + 14.0).max(ed.font_size * 1.5);

    let rtf = generate_rtf(&[RichTextSpan {
        text: ed.text.clone(),
        style: RichTextStyle {
            font_family: Some("Segoe UI".to_string()),
            font_size_pt: Some(ed.font_size as f32),
            color: Some(ed.color),
            bold: true,
            ..RichTextStyle::default()
        },
    }]);

    let mut obj = CaptureObject {
        object_id: Some(id),
        tool_mode: Some(ToolMode::Text),
        start_point: Some(ed.origin),
        end_point: Some(PointF::new(ed.origin.x + est_w, ed.origin.y + est_h)),
        foreground_color: Some(ed.color),
        font_family: Some("Segoe UI".to_string()),
        font_size: Some(ed.font_size),
        rtf_encoded_text: Some(encode_rtf_base64(&rtf)),
        placeholder_text: Some(ed.text.clone()),
        opacity: Some(100.0),
        ..CaptureObject::default()
    };
    obj.extra
        .insert("ToolHorizontalAlign".to_string(), serde_json::json!("Left"));
    obj.extra
        .insert("ToolVerticalAlign".to_string(), serde_json::json!("Top"));
    obj
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_edit_draw_undo_and_flatten() {
        let bmp = TiledBitmap::new_filled(200, 150, ColorRgba::WHITE);
        let mut qe = QuickEditState::default();
        assert!(!qe.is_engaged());

        // Draw a red rectangle
        qe.toggle_tool(QuickEditTool::Rectangle);
        assert!(qe.is_engaged());
        assert!(qe.begin_at(PointF::new(20.0, 20.0)));
        assert!(qe.update_drag(PointF::new(120.0, 90.0)));
        assert!(qe.finish_drag());
        assert_eq!(qe.objects.len(), 1);

        // Draw a blur region
        qe.toggle_tool(QuickEditTool::Blur);
        assert!(qe.begin_at(PointF::new(10.0, 10.0)));
        assert!(qe.update_drag(PointF::new(60.0, 50.0)));
        assert!(qe.finish_drag());
        assert_eq!(qe.objects.len(), 2);

        // Add inline text
        qe.toggle_tool(QuickEditTool::Text);
        assert!(qe.begin_at(PointF::new(30.0, 100.0)));
        qe.push_text("Hello!");
        assert!(qe.commit_text());
        assert_eq!(qe.objects.len(), 3);

        // Flatten produces exact dimensions and non-white pixels
        let (w, h, rgba) = qe.flatten_final_rgba(&bmp, None).expect("flatten succeeds");
        assert_eq!((w, h), (200, 150));
        assert_eq!(rgba.len(), 200 * 150 * 4);
        assert!(
            rgba.chunks_exact(4)
                .any(|px| px[0] != 255 || px[1] != 255 || px[2] != 255)
        );

        // Undo pops annotations in LIFO order
        assert!(qe.undo());
        assert_eq!(qe.objects.len(), 2);
        assert!(qe.undo());
        assert_eq!(qe.objects.len(), 1);
    }

    #[test]
    fn quick_edit_shift_objects_tracks_top_left_resize() {
        let mut qe = QuickEditState::default();
        qe.toggle_tool(QuickEditTool::Line);
        qe.begin_at(PointF::new(50.0, 60.0));
        qe.update_drag(PointF::new(100.0, 110.0));
        qe.finish_drag();

        qe.shift_objects(-10.0, 15.0);
        let obj = &qe.objects[0];
        assert_eq!(obj.start_point, Some(PointF::new(40.0, 75.0)));
        assert_eq!(obj.end_point, Some(PointF::new(90.0, 125.0)));
    }
}

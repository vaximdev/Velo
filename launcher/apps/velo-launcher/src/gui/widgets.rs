//! Interactive building blocks. Each one paints itself, registers its hit
//! area and draws the hover or focus outline.

use super::skin::*;
use crate::gui::*;

const FOCUS_SPRINGS: u32 = 920;
const TOGGLE_SPRINGS: u32 = 1000;
pub(crate) const SWITCH_W: f32 = 46.;
const SWITCH_H: f32 = 26.;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Tone {
    /// The one thing to do on the page.
    Lead,
    /// An option that is currently chosen.
    Chosen,
    Plain,
}

impl AppState {
    pub(crate) fn motionless(&self) -> bool {
        self.smoke || self.os_reduce || self.cfg.ui.reduce_motion
    }

    /// Position of an indeterminate meter, or a fixed one when motion is off.
    pub(crate) fn sweep(&mut self) -> f32 {
        if self.motionless() {
            return 0.45;
        }
        self.animate = true;
        (self.now() * 0.6).fract() as f32
    }

    pub(crate) fn spring(
        &mut self,
        identifier: u32,
        begin: f32,
        target: f32,
        token: SpringToken,
    ) -> f32 {
        let current_time = self.now();
        let goal = target as f64;
        let still = self.motionless();
        let spring = self
            .springs
            .entry(identifier)
            .or_insert_with(|| Spring::at_rest(begin as f64, token, current_time));
        if still {
            *spring = Spring::at_rest(goal, token, current_time);
        } else if spring.target != goal {
            spring.retarget(goal, current_time);
        }
        let moving = !spring.is_settled(current_time);
        let value = spring.sample(current_time, None) as f32;
        self.animate |= moving;
        value
    }

    /// Outline for whichever control is hovered (mouse) or focused (keys, pad).
    pub(crate) fn mark(&mut self, painter: &mut Painter, identifier: u32, area: Rect) {
        if !self.highlighted(identifier) {
            return;
        }
        if self.mode == InputMode::Pointer {
            painter.border(area, INK.alpha(0.4), 1., CORNER, None);
            return;
        }
        let chase = SpringToken {
            k: 5200.,
            ..SPRING_FOCUS
        };
        let mut edge = [area.x, area.y, area.w, area.h];
        for (index, v) in edge.iter_mut().enumerate() {
            *v = self.spring(FOCUS_SPRINGS + index as u32, *v, *v, chase);
        }
        let ring = Rect::new(edge[0], edge[1], edge[2], edge[3]).inset(-3., -3.);
        painter.border(ring, INK, 2., CORNER + 3., None);
    }

    /// Registers `r` as the clickable area for `id` and outlines it.
    pub(crate) fn target(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        piece: Part,
        area: Rect,
    ) {
        painter.hit(identifier, piece, area);
        self.mark(painter, identifier, area);
    }

    /// `id` 0 paints a button that cannot be used right now.
    pub(crate) fn button(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        this_rect: Rect,
        contents: &str,
        tone: Tone,
    ) {
        let hot = self.highlighted(identifier);
        let (fill, ink) = match tone {
            Tone::Lead => (if hot { Rgba::hex(0xffffff) } else { INK }, GROUND),
            Tone::Chosen => (Rgba::hex(0xd8d8dc), GROUND),
            Tone::Plain => (if hot { LIFTED } else { SURFACE }, INK),
        };
        let ink = if identifier == 0 { ink.alpha(0.4) } else { ink };
        painter.rect(this_rect, fill, CORNER);
        if tone == Tone::Plain {
            painter.border(this_rect, EDGE, 1., CORNER, None);
        }
        let displayed = clip(painter, contents, this_rect.w - 16., BODY);
        let baseline = this_rect.y + this_rect.h * 0.5 + 6.;
        painter.text_center(
            &displayed,
            this_rect.x + this_rect.w * 0.5,
            baseline,
            face(BODY),
            ink,
        );
        if identifier != 0 {
            self.target(painter, identifier, Part::Button, this_rect);
        }
    }

    pub(crate) fn plain(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        area: Rect,
        contents: &str,
    ) {
        self.button(painter, identifier, area, contents, Tone::Plain);
    }

    pub(crate) fn choice(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        area: Rect,
        contents: &str,
        enabled: bool,
    ) {
        self.button(
            painter,
            identifier,
            area,
            contents,
            if enabled { Tone::Chosen } else { Tone::Plain },
        );
    }

    /// Play is the launcher's one oversized control and carries its own glyph.
    pub(crate) fn play_button(&mut self, painter: &mut Painter, this_rect: Rect) {
        let size = (this_rect.h * 0.38).max(20.);
        painter.rect(
            this_rect,
            if self.highlighted(PLAY) {
                Rgba::hex(0xffffff)
            } else {
                INK
            },
            CORNER,
        );
        let data_word = painter.measure("PLAY", face(size), false);
        let glyph = size * 0.72;
        let x = this_rect.x + (this_rect.w - data_word - glyph - 14.) * 0.5;
        let mid = this_rect.y + this_rect.h * 0.5;
        painter.shape(
            Rect::new(x, mid - glyph * 0.6, glyph, glyph * 1.2),
            Shape::TriangleRight,
            GROUND,
        );
        write(
            painter,
            "PLAY",
            x + glyph + 14.,
            mid + size * 0.36,
            size,
            GROUND,
        );
        self.target(painter, PLAY, Part::Button, this_rect);
    }

    pub(crate) fn switch(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        x: f32,
        y: f32,
        enabled: bool,
    ) {
        let travel = if enabled { SWITCH_W - SWITCH_H } else { 0. };
        let location = self.spring(TOGGLE_SPRINGS + identifier, travel, travel, SPRING_TOGGLE);
        let (track, knob) = if enabled {
            (INK, GROUND)
        } else {
            (EDGE, MUTED)
        };
        painter.rect(Rect::new(x, y, SWITCH_W, SWITCH_H), track, SWITCH_H * 0.5);
        let d = SWITCH_H - 8.;
        painter.rect(Rect::new(x + 4. + location, y + 4., d, d), knob, d * 0.5);
    }

    /// A full-width row whose whole area flips a switch.
    pub(crate) fn switch_row(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        area: Rect,
        contents: &str,
        enabled: bool,
    ) {
        self.switch_row_tinted(painter, identifier, area, contents, enabled, INK);
    }

    pub(crate) fn switch_row_tinted(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        area: Rect,
        contents: &str,
        enabled: bool,
        ink: Rgba,
    ) {
        self.field(painter, identifier, area);
        let mid = area.y + area.h * 0.5;
        line(
            painter,
            contents,
            area.x + 14.,
            mid + 6.,
            area.w - SWITCH_W - 38.,
            BODY,
            ink,
        );
        self.switch(
            painter,
            identifier,
            area.right() - SWITCH_W - 12.,
            mid - SWITCH_H * 0.5,
            enabled,
        );
        self.target(painter, identifier, Part::Toggle, area);
    }

    /// A labelled row with arrows either side of its current value.
    pub(crate) fn stepper_row(
        &mut self,
        painter: &mut Painter,
        identifier: u32,
        area: Rect,
        contents: &str,
        value: &str,
    ) {
        self.field(painter, identifier, area);
        let side = area.h - 8.;
        let following = Rect::new(area.right() - side - 4., area.y + 4., side, side);
        let displayed = Rect::new(following.x - 134., area.y + 4., 134., side);
        let previous = Rect::new(displayed.x - side, area.y + 4., side, side);
        let mid = area.y + area.h * 0.5;
        line(
            painter,
            contents,
            area.x + 14.,
            mid + 6.,
            previous.x - area.x - 22.,
            BODY,
            INK,
        );
        let value = clip(painter, value, displayed.w - 8., BODY);
        painter.text_center(
            &value,
            displayed.x + displayed.w * 0.5,
            mid + 6.,
            face(BODY),
            INK,
        );
        arrows(painter, previous, following);
        painter.hit(identifier, Part::StepLeft, previous);
        painter.hit(identifier, Part::Value, displayed);
        painter.hit(identifier, Part::StepRight, following);
        self.mark(painter, identifier, area);
    }

    fn field(&mut self, painter: &mut Painter, identifier: u32, this_rect: Rect) {
        painter.rect(
            this_rect,
            if self.highlighted(identifier) {
                LIFTED
            } else {
                WELL
            },
            6.,
        );
        painter.border(this_rect, EDGE.alpha(0.6), 1., 6., None);
    }
}

pub(crate) fn arrows(painter: &mut Painter, previous: Rect, following: Rect) {
    for (r, shape) in [
        (previous, Shape::TriangleLeft),
        (following, Shape::TriangleRight),
    ] {
        let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        painter.shape(Rect::new(cx - 5., cy - 7., 10., 14.), shape, MUTED);
    }
}

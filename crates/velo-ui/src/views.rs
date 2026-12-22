use crate::theme::SpringToken;
use bytemuck::Zeroable;
use std::array;

use crate::blur::{DESIGN_HEIGHT, DESIGN_WIDTH, ui_scale};
use crate::hits::Part;
use crate::motion::Spring;
use crate::primitives::{
    FramePacket, Kind, OutputSpec, PacketError, QuadInstance, Rect, SLOT_CORNER, SLOT_MIDDLE,
    SLOT_TOP, Shape, pack_radius,
};
use crate::text::{TextSystem, Weight};
use crate::theme::{Rgba, SPRING_FOCUS, SPRING_TOGGLE, TypeToken, ty, vd};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    LauncherHome,
    LauncherGraphics,
    IngameQuicksheetHud,
    IngameCompactHud,
}

impl Scene {
    pub const ALL: [Scene; 4] = [
        Scene::LauncherHome,
        Scene::LauncherGraphics,
        Scene::IngameQuicksheetHud,
        Scene::IngameCompactHud,
    ];

    pub fn file_name(self) -> &'static str {
        match self {
            Scene::LauncherHome => "launcher_home.png",
            Scene::LauncherGraphics => "launcher_graphics.png",
            Scene::IngameQuicksheetHud => "ingame_quicksheet_hud.png",
            Scene::IngameCompactHud => "ingame_compact_hud.png",
        }
    }

    pub fn is_launcher(self) -> bool {
        matches!(self, Scene::LauncherHome | Scene::LauncherGraphics)
    }
}

pub const HUD_ALPHA: u8 = 250;
pub const MAX_CLIP_DEPTH: usize = 8;
pub const SHEET_MIN_W: f32 = 560.0;
pub const SHEET_MAX_W: f32 = 760.0;
pub const SHEET_FRACTION: f32 = 0.35;
pub const MENU_KEY: &str = "≡";
pub const PRODUCT_NAME: &str = "VELO";

pub const PRESETS: [(&str, &str); 5] = [
    ("Low-End PC", "1080p · 30+ fps"),
    ("Series S (XSS)", "1440p · 30 fps"),
    ("Series X (XSX)", "4K · 30 fps"),
    ("PS5 Pro", "4K · 60 fps"),
    ("Cinematic", "4K · RT max"),
];
pub const RECOMMENDED_PRESET: usize = 3;
pub const RECOMMENDED_LABEL: &str = "PS5 Pro · Recommended";

pub const FG_ROW_TEXT: &str = "144 Hz VRR → 69 base / ~138 shown";
pub const CONFLICT_TEXT: &str = "Conflicts with Streamline · ";
pub const HUD_LINE_FPS: &str = "69 base · ~138 shown · Skodar 2×";
pub const HUD_LINE_LOW: &str = "1% low 61.4";
pub const HUD_LINE_TIMES: &str = "CPU 11.8 ms · GPU 12.1 ms";
pub const COMPACT_RATE: &str = "~138 shown · 69 base";
pub const HINT_PILL: &str = "F10 / Start+Select for Settings";
pub const RESTART_SETTING: &str = "Ray Tracing Quality";
pub const RESTART_REASON: &str = "Ray Tracing Quality applies on next launch";
pub const WHY_TEXT: &str = "Your display runs at 144 Hz with VRR. 69 base fps doubles to ~138 shown, which stays inside the VRR window with headroom.";

pub mod node {
    pub const PLAY: u32 = 1;
    pub const PRESET_BASE: u32 = 10;
    pub const NAV_BASE: u32 = 20;
    pub const RAIL_BASE: u32 = 30;
    pub const MODE_SWITCH: u32 = 40;
    pub const ROW_BASE: u32 = 50;
    pub const FIX: u32 = 70;
    pub const WHY: u32 = 71;
    pub const TAB_BASE: u32 = 80;
    pub const SLIDER_BASE: u32 = 90;
    pub const QUICK_ROW_BASE: u32 = 100;
    pub const QUICK_FG: u32 = 110;
    pub const COMPARE: u32 = 111;
    pub const RESTART: u32 = 99;
}

pub struct Painter<'a> {
    packet: &'a mut FramePacket,
    text: &'a mut TextSystem,
    pub s: f32,
    origin: [f32; 2],
    full: [f32; 2],
    clip_stack: [u32; MAX_CLIP_DEPTH + 1],
    depth: usize,
    opacity: u8,
    error: Option<PacketError>,
}

fn q(category: Kind, area: [f32; 4], color: Rgba) -> QuadInstance {
    let mut zeroed_result = QuadInstance::zeroed();
    zeroed_result.kind = category as u8;
    zeroed_result.rect = area;
    zeroed_result.color[0] = color.pack();
    zeroed_result.opacity = 255;
    zeroed_result
}

impl<'a> Painter<'a> {
    pub fn new(packet: &'a mut FramePacket, contents: &'a mut TextSystem) -> Self {
        let (w, h) = (packet.width(), packet.height());
        let s = ui_scale(w, h).max(1e-3);
        Self {
            packet,
            text: contents,
            s,
            origin: [0.0; 2],
            full: [w as f32 / s, h as f32 / s],
            clip_stack: [0; MAX_CLIP_DEPTH + 1],
            depth: 0,
            opacity: 255,
            error: None,
        }
    }

    pub fn set_opacity(&mut self, opacity: f32) {
        self.opacity = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    }

    pub fn opacity(&self) -> f32 {
        self.opacity as f32 / 255.0
    }

    pub fn depth(&self) -> usize {
        self.depth
    }

    pub fn error(&self) -> Option<PacketError> {
        self.error
    }

    fn fail(&mut self, packet_error: PacketError) {
        self.error.get_or_insert(packet_error);
    }

    pub fn full_w(&self) -> f32 {
        self.full[0]
    }

    pub fn full_h(&self) -> f32 {
        self.full[1]
    }

    pub fn set_screen_origin(&mut self) {
        self.origin = [0.0; 2];
    }

    pub fn set_safe_origin(&mut self) {
        self.origin = [
            ((self.full[0] - DESIGN_WIDTH) * 0.5).max(0.0),
            ((self.full[1] - DESIGN_HEIGHT) * 0.5).max(0.0),
        ];
    }

    pub fn begin_slot(&mut self, bit: u32) {
        if let Err(error) = self.packet.begin_slot(bit) {
            self.fail(error);
        }
    }

    fn clip(&self) -> u32 {
        self.clip_stack[self.depth]
    }

    pub fn clip_rect(&self) -> Rect {
        let c = self.packet.clips()[self.clip() as usize];
        Rect::new(c[0], c[1], c[2] - c[0], c[3] - c[1])
    }

    fn tx(&self, x: f32) -> f32 {
        (x + self.origin[0]) * self.s
    }

    fn ty(&self, y: f32) -> f32 {
        (y + self.origin[1]) * self.s
    }

    pub fn px(&self, area: Rect) -> Rect {
        Rect::new(
            self.tx(area.x),
            self.ty(area.y),
            area.w * self.s,
            area.h * self.s,
        )
        .snapped()
    }

    fn edges(&self, area: Rect) -> [f32; 4] {
        let px_result = self.px(area);
        [
            px_result.x,
            px_result.y,
            px_result.right(),
            px_result.bottom(),
        ]
    }

    fn push(&mut self, mut quad: QuadInstance) {
        quad.clip = self.clip();
        quad.opacity = self.opacity;
        if let Err(error) = self.packet.push_quad(quad) {
            self.fail(error);
        }
    }

    pub fn push_clip(&mut self, area: Rect) {
        if self.depth >= MAX_CLIP_DEPTH {
            self.fail(PacketError::ClipDepth);
            return;
        }
        let edges_result = self.edges(area);
        let parent = self.packet.clips()[self.clip() as usize];
        let c = [
            edges_result[0].max(parent[0]),
            edges_result[1].max(parent[1]),
            edges_result[2].min(parent[2]),
            edges_result[3].min(parent[3]),
        ];
        match self.packet.push_clip(c) {
            Ok(index) => {
                self.depth += 1;
                self.clip_stack[self.depth] = index;
            }
            Err(error) => self.fail(error),
        }
    }

    pub fn pop_clip(&mut self) {
        if self.depth == 0 {
            self.fail(PacketError::ClipUnderflow);
            return;
        }
        self.depth -= 1;
    }

    pub fn rect(&mut self, this_rect: Rect, color: Rgba, radius: f32) {
        self.rect_corners(this_rect, color, [radius; 4]);
    }

    pub fn rect_corners(&mut self, area: Rect, color: Rgba, radii: [f32; 4]) {
        let mut quad = q(Kind::Solid, self.edges(area), color);
        quad.radii = radii.map(|this_radii| pack_radius(this_radii * self.s));
        self.push(quad);
    }

    pub fn shape(&mut self, area: Rect, shape: Shape, color: Rgba) {
        let mut quad = q(
            Kind::Solid,
            [
                self.tx(area.x),
                self.ty(area.y),
                self.tx(area.right()),
                self.ty(area.bottom()),
            ],
            color,
        );
        quad.shape = shape as u8;
        self.push(quad);
    }

    pub fn gradient(&mut self, area: Rect, stops: [Rgba; 3], angle_deg: f32, radius: f32) {
        let mut quad = q(Kind::Gradient, self.edges(area), stops[0]);
        quad.color = stops.map(Rgba::pack);
        quad.param = angle_deg;
        quad.radii = [pack_radius(radius * self.s); 4];
        self.push(quad);
    }

    pub fn border(
        &mut self,
        area: Rect,
        color: Rgba,
        stroke: f32,
        radius: f32,
        glow: Option<(Rgba, f32)>,
    ) {
        let mut quad = q(Kind::Border, self.edges(area), color);
        quad.stroke = (stroke * self.s).max(1.0);
        quad.radii = [pack_radius(radius * self.s); 4];
        if let Some((c, px)) = glow {
            quad.color[1] = c.pack();
            quad.param = px * self.s;
        }
        self.push(quad);
    }

    pub fn glass(&mut self, this_rect: Rect, tint: Rgba, radii: [f32; 4], sheen: f32) {
        let edges_result = self.edges(this_rect);
        let mut quad = q(Kind::Glass, edges_result, tint);
        quad.color[1] = vd::GLASS_EDGE.pack();
        quad.param = vd::GLASS_DIM;
        quad.stroke = (1.0 * self.s).max(1.0);
        quad.sheen = (sheen.clamp(0.0, 1.0) * 255.0).round() as u8;
        quad.radii = radii.map(|this_radii| pack_radius(this_radii * self.s));
        self.push(quad);
        let w = i32::try_from(self.packet.width()).unwrap_or(i32::MAX);
        let try_from_result = i32::try_from(self.packet.height()).unwrap_or(i32::MAX);
        let area = [
            (edges_result[0] as i32).clamp(0, w),
            (edges_result[1] as i32).clamp(0, try_from_result),
            (edges_result[2].ceil() as i32).clamp(0, w),
            (edges_result[3].ceil() as i32).clamp(0, try_from_result),
        ];
        if area[2] > area[0] && area[3] > area[1] {
            if let Err(error) = self.packet.push_glass(area) {
                self.fail(error);
            }
        }
    }

    pub fn segment(&mut self, first: [f32; 2], second: [f32; 2], width: f32, color: Rgba) {
        let mut quad = q(
            Kind::SparklineSeg,
            [
                self.tx(first[0]),
                self.ty(first[1]),
                self.tx(second[0]),
                self.ty(second[1]),
            ],
            color,
        );
        quad.stroke = width * self.s;
        self.push(quad);
    }

    pub fn text_px(&self, token: TypeToken) -> f32 {
        (token.size * self.s).round().max(1.0)
    }

    pub fn measure(&mut self, this_text: &str, token: TypeToken, tabular: bool) -> f32 {
        let px = self.text_px(token);
        self.text.measure(this_text, weight(token), px, tabular) / self.s
    }

    pub fn text(
        &mut self,
        this_text: &str,
        x: f32,
        baseline: f32,
        token: TypeToken,
        color: Rgba,
        tabular: bool,
    ) -> f32 {
        let px = self.text_px(token);
        let clip = self.clip();
        let (ox, oy) = (self.tx(x).round(), self.ty(baseline).round());
        let opacity = self.opacity;
        let packet = &mut *self.packet;
        let mut error = None;
        let width = self
            .text
            .layout(this_text, weight(token), px, tabular, ox, oy, |g| {
                let w = (g.uv[2] - g.uv[0]) as f32;
                let h = (g.uv[3] - g.uv[1]) as f32;
                let mut quad = q(
                    Kind::Glyph,
                    [g.x as f32, g.y as f32, g.x as f32 + w, g.y as f32 + h],
                    color,
                );
                quad.uv = g.uv;
                quad.clip = clip;
                quad.opacity = opacity;
                if let Err(this_error) = packet.push_quad(quad) {
                    error.get_or_insert(this_error);
                }
            });
        if let Some(this_error) = error {
            self.fail(this_error);
        }
        width / self.s
    }

    pub fn text_right(
        &mut self,
        this_text: &str,
        right: f32,
        baseline: f32,
        token: TypeToken,
        color: Rgba,
        tabular: bool,
    ) -> f32 {
        let w = self.measure(this_text, token, tabular);
        self.text(this_text, right - w, baseline, token, color, tabular);
        right - w
    }

    pub fn text_center(
        &mut self,
        this_text: &str,
        cx: f32,
        baseline: f32,
        token: TypeToken,
        color: Rgba,
    ) {
        let w = self.measure(this_text, token, false);
        self.text(this_text, cx - w * 0.5, baseline, token, color, false);
    }

    fn wrap_lines(
        &mut self,
        contents: &str,
        maximum_w: f32,
        token: TypeToken,
        mut text_line: impl FnMut(&mut Self, &str, usize),
    ) -> usize {
        let mut begin = 0usize;
        let mut finish = 0usize;
        let mut n = 0usize;
        for (index, data_word) in contents.split(' ').enumerate() {
            let word_start = contents[finish..]
                .find(data_word)
                .map_or(finish, |value| finish + value);
            let word_end = word_start + data_word.len();
            if index > 0 && self.measure(&contents[begin..word_end], token, false) > maximum_w {
                text_line(self, &contents[begin..finish], n);
                n += 1;
                begin = word_start;
            }
            finish = word_end;
        }
        if finish > begin {
            text_line(self, &contents[begin..finish], n);
            n += 1;
        }
        n
    }

    pub fn wrap(
        &mut self,
        this_text: &str,
        x: f32,
        baseline: f32,
        maximum_w: f32,
        token: TypeToken,
        color: Rgba,
    ) -> f32 {
        let wrap_lines_result = self.wrap_lines(this_text, maximum_w, token, |p, l, i| {
            p.text(l, x, baseline + i as f32 * token.line, token, color, false);
        });
        baseline + wrap_lines_result.saturating_sub(1) as f32 * token.line
    }

    pub fn wrapped_height(&mut self, contents: &str, maximum_w: f32, token: TypeToken) -> f32 {
        let wrap_lines_result = self.wrap_lines(contents, maximum_w, token, |_, _, _| {});
        wrap_lines_result as f32 * token.line
    }

    pub fn check(&mut self, x: f32, y: f32, size: f32, color: Rgba) {
        let w = (size * 0.14).max(1.6);
        self.segment(
            [x, y + size * 0.55],
            [x + size * 0.38, y + size * 0.9],
            w,
            color,
        );
        self.segment(
            [x + size * 0.38, y + size * 0.9],
            [x + size, y + size * 0.12],
            w,
            color,
        );
    }

    pub fn restart_icon(&mut self, cx: f32, cy: f32, amount: f32, color: Rgba) {
        let steps = 14;
        let (a0, a1) = (-0.35f32, 4.6f32);
        let point = |this_amount: f32| {
            [
                cx + amount * this_amount.cos(),
                cy + amount * this_amount.sin(),
            ]
        };
        for index in 0..steps {
            let t0 = a0 + (a1 - a0) * index as f32 / steps as f32;
            let t1 = a0 + (a1 - a0) * (index + 1) as f32 / steps as f32;
            self.segment(point(t0), point(t1), 2.0, color);
        }
        let tip = point(a0);
        self.shape(
            Rect::new(tip[0] - 5.0, tip[1] - 8.0, 10.0, 8.0),
            Shape::TriangleUp,
            color,
        );
    }

    pub fn keycap(&mut self, label: &str, x: f32, cy: f32, color: Rgba) -> f32 {
        let tw = self.measure(label, ty::OVERLINE, false);
        let w = (tw + 14.0).max(26.0);
        let this_rect = Rect::new(x, cy - 13.0, w, 26.0);
        self.rect(this_rect, vd::SURFACE_HOVER.with_alpha(220), 7.0);
        self.border(this_rect, vd::BORDER_CONTROL, 1.0, 7.0, None);
        if label == MENU_KEY {
            for dy in [-5.0, 0.0, 5.0] {
                self.rect(
                    Rect::new(x + w * 0.5 - 6.0, cy + dy - 1.0, 12.0, 2.0),
                    color,
                    1.0,
                );
            }
        } else {
            self.text_center(label, x + w * 0.5, cy + 5.0, ty::OVERLINE, color);
        }
        w
    }

    pub fn hit(&mut self, node: u32, piece: Part, area: Rect) {
        let clip = self.clip_rect();
        let px_result = self.px(area);
        if let Err(error) = self.packet.hits_mut().push(node, piece, px_result, clip) {
            self.fail(error);
        }
    }

    pub fn hit_row(&mut self, node: u32, area: Rect, split_x: f32) {
        let clip = self.clip_rect();
        let px_result = self.px(area);
        let split = self.tx(split_x).round();
        if let Err(error) = self
            .packet
            .hits_mut()
            .push_row(node, px_result, split, clip)
        {
            self.fail(error);
        }
    }

    pub fn hit_stepper(&mut self, node: u32, area: Rect, split_x: f32) {
        let clip = self.clip_rect();
        let px_result = self.px(area);
        let split = self.tx(split_x).round();
        if let Err(error) = self
            .packet
            .hits_mut()
            .push_stepper(node, px_result, split, clip)
        {
            self.fail(error);
        }
    }

    pub fn hit_slider(&mut self, node: u32, track: Rect, knob_x: f32) {
        let clip = self.clip_rect();
        let px_result = self.px(track);
        let (s, kx) = (self.s, self.tx(knob_x));
        if let Err(error) = self
            .packet
            .hits_mut()
            .push_slider(node, px_result, kx, clip, s)
        {
            self.fail(error);
        }
    }
}

fn weight(token: TypeToken) -> Weight {
    if token.semibold {
        Weight::Semibold
    } else {
        Weight::Regular
    }
}

pub struct SceneState {
    pub t: f64,
}

impl Default for SceneState {
    fn default() -> Self {
        Self { t: 1.2 }
    }
}

fn spring_pos(token: SpringToken, origin: f64, destination: f64, amount: f64) -> f32 {
    let mut at_rest_result = Spring::at_rest(origin, token, 0.0);
    at_rest_result.retarget(destination, 0.0);
    at_rest_result.eval(amount).x as f32
}

pub fn build(
    scene: Scene,
    packet: &mut FramePacket,
    contents: &mut TextSystem,
    specification: OutputSpec,
    revision: u64,
    current_state: &SceneState,
) -> Result<(), PacketError> {
    packet.reset(specification, revision);
    contents.set_scale(ui_scale(specification.width, specification.height));
    let mut painter = Painter::new(packet, contents);
    match scene {
        Scene::LauncherHome => {
            painter.begin_slot(SLOT_MIDDLE);
            launcher_home(&mut painter, current_state);
        }
        Scene::LauncherGraphics => {
            painter.begin_slot(SLOT_MIDDLE);
            launcher_graphics(&mut painter, current_state);
        }
        Scene::IngameQuicksheetHud => {
            painter.begin_slot(SLOT_CORNER);
            full_hud(&mut painter);
            painter.begin_slot(SLOT_MIDDLE);
            quicksheet(&mut painter, current_state);
        }
        Scene::IngameCompactHud => {
            painter.begin_slot(SLOT_CORNER);
            compact_hud(&mut painter);
            painter.begin_slot(SLOT_TOP);
            hint_pill(&mut painter);
        }
    }
    if painter.depth != 0 {
        painter.fail(PacketError::ClipDepth);
    }
    let error = painter.error();
    packet.finish();
    packet.set_atlas_generation(contents.atlas().generation());
    match error {
        Some(this_error) => Err(this_error),
        None => packet.validate(specification).map(|_| ()),
    }
}

fn wordmark(painter: &mut Painter, x: f32, baseline: f32) {
    let w = painter.text(
        PRODUCT_NAME,
        x,
        baseline,
        ty::TITLE_M,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.gradient(
        Rect::new(x, baseline + 8.0, w, 3.0),
        vd::SUNSET_STOPS,
        90.0,
        1.5,
    );
}

fn play_button(painter: &mut Painter, area: Rect) {
    painter.border(
        area,
        vd::PLAY_GLOW.with_alpha(0),
        1.0,
        vd::RADIUS_PILL,
        Some((vd::PLAY_GLOW, 18.0)),
    );
    painter.gradient(
        area,
        vd::SUNSET_STOPS,
        vd::SUNSET_ANGLE_DEG,
        vd::RADIUS_PILL,
    );
    painter.shape(
        Rect::new(area.x + 34.0, area.y + area.h * 0.5 - 11.0, 18.0, 22.0),
        Shape::TriangleRight,
        vd::ON_ACCENT,
    );
    painter.text(
        "PLAY",
        area.x + 66.0,
        area.y + area.h * 0.5 + 8.0,
        ty::TITLE_M,
        vd::ON_ACCENT,
        false,
    );
    painter.hit(node::PLAY, Part::Button, area);
}

fn preset_chip(painter: &mut Painter, this_rect: Rect, number: usize, selected: bool) {
    let (name, caption) = PRESETS[number];
    if selected {
        painter.rect(this_rect, vd::FOCUS_FILL, vd::RADIUS_M);
        painter.border(
            this_rect,
            vd::FOCUS_RING,
            2.0,
            vd::RADIUS_M,
            Some((vd::FOCUS_GLOW, 14.0)),
        );
    } else {
        painter.rect(this_rect, vd::SURFACE_OVERLAY.with_alpha(150), vd::RADIUS_M);
        painter.border(this_rect, vd::BORDER_STRONG, 1.0, vd::RADIUS_M, None);
    }
    let caption_color = if selected {
        vd::TEXT_PRIMARY
    } else {
        vd::TEXT_SECONDARY
    };
    painter.text(
        name,
        this_rect.x + 18.0,
        this_rect.y + 34.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.text(
        caption,
        this_rect.x + 18.0,
        this_rect.y + 58.0,
        ty::CAPTION,
        caption_color,
        false,
    );
    if number == RECOMMENDED_PRESET {
        let label = "Recommended";
        let w = painter.measure(label, ty::OVERLINE, false) + 20.0;
        let fits = painter.measure(name, ty::LABEL, false) + 18.0 + 12.0 + w + 12.0 <= this_rect.w;
        let badge = if fits {
            Rect::new(this_rect.right() - w - 12.0, this_rect.y + 14.0, w, 24.0)
        } else {
            Rect::new(this_rect.right() - w - 10.0, this_rect.y - 12.0, w, 24.0)
        };
        painter.gradient(
            badge,
            vd::SUNSET_STOPS,
            vd::SUNSET_ANGLE_DEG,
            vd::RADIUS_PILL,
        );
        painter.text(
            label,
            badge.x + 10.0,
            badge.y + 17.0,
            ty::OVERLINE,
            vd::ON_ACCENT,
            false,
        );
    }
    painter.hit(node::PRESET_BASE + number as u32, Part::Chip, this_rect);
}

fn preset_strip(painter: &mut Painter, x: f32, y: f32, total_w: f32, selected: usize) {
    let gap = 14.0;
    let w = (total_w - gap * 4.0) / 5.0;
    for index in 0..5 {
        preset_chip(
            painter,
            Rect::new(x + index as f32 * (w + gap), y, w, 76.0),
            index,
            index == selected,
        );
    }
}

fn launcher_scrim(painter: &mut Painter) {
    painter.set_screen_origin();
    let (w, h) = (painter.full_w(), painter.full_h());
    let copy_edge = ((w - DESIGN_WIDTH) * 0.5).max(0.0) + 720.0;
    painter.gradient(
        Rect::new(0.0, 0.0, copy_edge * 2.0, h),
        [
            vd::SURFACE_VOID.with_alpha(250),
            vd::SURFACE_VOID.with_alpha(245),
            vd::SURFACE_VOID.with_alpha(0),
        ],
        90.0,
        0.0,
    );
    painter.gradient(
        Rect::new(0.0, h - 480.0, w, 480.0),
        [
            vd::SURFACE_VOID.with_alpha(0),
            vd::SURFACE_VOID.with_alpha(240),
            vd::SURFACE_VOID.with_alpha(252),
        ],
        180.0,
        0.0,
    );
    painter.gradient(
        Rect::new(0.0, 0.0, w, 176.0),
        [
            vd::SURFACE_VOID.with_alpha(250),
            vd::SURFACE_VOID.with_alpha(245),
            vd::SURFACE_VOID.with_alpha(0),
        ],
        180.0,
        0.0,
    );
    painter.set_safe_origin();
}

fn top_nav(painter: &mut Painter, active: usize, current_state: &SceneState) {
    wordmark(painter, 72.0, 64.0);
    let items = ["Play", "Graphics", "Mods", "Library"];
    let mut x = 440.0;
    let mut slots = [(0.0f32, 0.0f32); 4];
    for (index, label) in items.iter().enumerate() {
        let w = painter.measure(label, ty::LABEL, false) + 36.0;
        slots[index] = (x, w);
        x += w + 8.0;
    }
    let slot = slots[0];
    let destination = slots[active];
    let px = spring_pos(
        SPRING_FOCUS,
        slot.0 as f64,
        destination.0 as f64,
        current_state.t,
    );
    let pw = spring_pos(
        SPRING_FOCUS,
        slot.1 as f64,
        destination.1 as f64,
        current_state.t,
    );
    painter.rect(
        Rect::new(px, 36.0, pw, 42.0),
        vd::SURFACE_HOVER.with_alpha(200),
        vd::RADIUS_PILL,
    );
    painter.border(
        Rect::new(px, 36.0, pw, 42.0),
        vd::BORDER_STRONG,
        1.0,
        vd::RADIUS_PILL,
        None,
    );
    for (index, label) in items.iter().enumerate() {
        let (sx, sw) = slots[index];
        let color = if index == active {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        painter.text(label, sx + 18.0, 63.0, ty::LABEL, color, false);
        painter.hit(
            node::NAV_BASE + index as u32,
            Part::Tab,
            Rect::new(sx, 36.0, sw, 42.0),
        );
    }
    let avatar = Rect::new(DESIGN_WIDTH - 72.0 - 44.0, 35.0, 44.0, 44.0);
    painter.gradient(
        avatar,
        [vd::ACCENT_CYAN, vd::STATUS_INFO, vd::STATUS_EXPERIMENTAL],
        135.0,
        vd::RADIUS_PILL,
    );
    painter.text_center(
        "P1",
        avatar.x + 22.0,
        avatar.y + 28.0,
        ty::LABEL,
        vd::ON_ACCENT,
    );
}

fn hint_bar(painter: &mut Painter, hints: &[(&str, &str)]) {
    let mut x = DESIGN_WIDTH - 72.0;
    for (lookup_key, label) in hints.iter().rev() {
        let lw = painter.measure(label, ty::CAPTION, false);
        x -= lw;
        painter.text(label, x, 1036.0, ty::CAPTION, vd::TEXT_SECONDARY, false);
        let kw = painter.measure(lookup_key, ty::OVERLINE, false) + 14.0;
        x -= kw.max(26.0) + 10.0;
        painter.keycap(lookup_key, x, 1031.0, vd::TEXT_PRIMARY);
        x -= 28.0;
    }
}

fn launcher_home(painter: &mut Painter, current_state: &SceneState) {
    launcher_scrim(painter);
    top_nav(painter, 0, current_state);
    painter.text(
        "XBOX SERIES · D3D12",
        72.0,
        300.0,
        ty::OVERLINE,
        vd::ACCENT_SUNSET,
        false,
    );
    painter.text(
        PRODUCT_NAME,
        70.0,
        366.0,
        ty::DISPLAY,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.wrap(
        "Experimental drop-in launcher. Your preset, frame generation and display settings are checked before every launch.",
        72.0,
        412.0,
        620.0,
        ty::BODY,
        vd::TEXT_SECONDARY,
    );
    play_button(painter, Rect::new(72.0, 490.0, 250.0, 68.0));
    let prepared = Rect::new(344.0, 502.0, 260.0, 44.0);
    painter.rect(
        prepared,
        vd::SURFACE_RAISED.with_alpha(200),
        vd::RADIUS_PILL,
    );
    painter.border(prepared, vd::BORDER_STRONG, 1.0, vd::RADIUS_PILL, None);
    painter.rect(
        Rect::new(prepared.x + 18.0, prepared.y + 17.0, 10.0, 10.0),
        vd::STATUS_SUCCESS,
        vd::RADIUS_PILL,
    );
    painter.text(
        "Ready · shaders warm",
        prepared.x + 40.0,
        prepared.y + 28.0,
        ty::CAPTION,
        vd::TEXT_PRIMARY,
        false,
    );

    let panel = Rect::new(56.0, 724.0, DESIGN_WIDTH - 112.0, 250.0);
    painter.glass(panel, vd::GLASS_TINT_SHEET, [vd::RADIUS_L; 4], 0.08);
    painter.text(
        "GRAPHICS PRESET",
        panel.x + 28.0,
        panel.y + 42.0,
        ty::OVERLINE,
        vd::TEXT_TERTIARY,
        false,
    );
    painter.text_right(
        RECOMMENDED_LABEL,
        panel.right() - 28.0,
        panel.y + 42.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        false,
    );
    preset_strip(
        painter,
        panel.x + 28.0,
        panel.y + 64.0,
        panel.w - 56.0,
        RECOMMENDED_PRESET,
    );
    let statistics = [
        ("Display", "3840 × 2160 · 144 Hz VRR"),
        ("Frame generation", "Skodar FG 2×"),
        ("Upscaler", "DLSS K · Quality"),
    ];
    let column_w = (panel.w - 56.0) / 3.0;
    for (index, (k, v)) in statistics.iter().enumerate() {
        let x = panel.x + 28.0 + index as f32 * column_w;
        painter.check(x, panel.y + 176.0, 14.0, vd::STATUS_SUCCESS);
        painter.text(
            k,
            x + 26.0,
            panel.y + 190.0,
            ty::CAPTION,
            vd::TEXT_TERTIARY,
            false,
        );
        painter.text(
            v,
            x + 26.0,
            panel.y + 216.0,
            ty::LABEL,
            vd::TEXT_PRIMARY,
            false,
        );
    }
    hint_bar(
        painter,
        &[("A", "Play"), ("Y", "Graphics"), (MENU_KEY, "Settings")],
    );
}

fn toggle(
    painter: &mut Painter,
    x: f32,
    cy: f32,
    enabled: bool,
    current_state: &SceneState,
    node_id: u32,
) {
    let track = Rect::new(x, cy - 14.0, 52.0, 28.0);
    let knob_x = spring_pos(
        SPRING_TOGGLE,
        if enabled { 0.0 } else { 24.0 } as f64,
        if enabled { 24.0 } else { 0.0 },
        current_state.t,
    );
    if enabled {
        painter.gradient(
            track,
            vd::SUNSET_STOPS,
            vd::SUNSET_ANGLE_DEG,
            vd::RADIUS_PILL,
        );
    } else {
        painter.rect(track, vd::SURFACE_HOVER, vd::RADIUS_PILL);
        painter.border(track, vd::BORDER_CONTROL, 1.0, vd::RADIUS_PILL, None);
    }
    let knob = if enabled {
        vd::TEXT_PRIMARY
    } else {
        vd::TEXT_SECONDARY
    };
    painter.rect(
        Rect::new(x + 4.0 + knob_x, cy - 10.0, 20.0, 20.0),
        knob,
        vd::RADIUS_PILL,
    );
    painter.hit(
        node_id,
        Part::Toggle,
        Rect::new(x - 6.0, cy - 20.0, 64.0, 40.0),
    );
}

fn stepper(painter: &mut Painter, right: f32, cy: f32, value: &str, contents: Rgba) {
    painter.shape(
        Rect::new(right - 10.0, cy - 7.0, 10.0, 14.0),
        Shape::TriangleRight,
        contents,
    );
    let x = painter.text_right(
        value,
        right - 22.0,
        cy + 6.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.shape(
        Rect::new(x - 22.0, cy - 7.0, 10.0, 14.0),
        Shape::TriangleLeft,
        contents,
    );
}

fn slider(
    painter: &mut Painter,
    x: f32,
    cy: f32,
    w: f32,
    value: f32,
    default: f32,
    sunset: bool,
    node_id: u32,
) {
    let track = Rect::new(x, cy - 3.0, w, 6.0);
    painter.rect(track, vd::SURFACE_HOVER, vd::RADIUS_PILL);
    let fill = Rect::new(x, cy - 3.0, w * value, 6.0);
    if sunset {
        painter.gradient(fill, vd::SUNSET_STOPS, 90.0, vd::RADIUS_PILL);
    } else {
        painter.rect(fill, vd::ACCENT_CYAN, vd::RADIUS_PILL);
    }
    let tick_x = x + w * default;
    painter.rect(
        Rect::new(tick_x - 1.0, cy - 11.0, 2.0, 22.0),
        vd::TEXT_TERTIARY,
        1.0,
    );
    let kx = x + w * value;
    painter.border(
        Rect::new(kx - 11.0, cy - 11.0, 22.0, 22.0),
        vd::TEXT_PRIMARY.with_alpha(0),
        1.0,
        vd::RADIUS_PILL,
        Some((Rgba::hex(0x000000).with_alpha(120), 6.0)),
    );
    painter.rect(
        Rect::new(kx - 11.0, cy - 11.0, 22.0, 22.0),
        vd::TEXT_PRIMARY,
        vd::RADIUS_PILL,
    );
    painter.hit_slider(node_id, track, kx);
}

fn conflict_badge(painter: &mut Painter, x: f32, cy: f32) -> f32 {
    painter.shape(
        Rect::new(x, cy - 10.0, 20.0, 20.0),
        Shape::Octagon,
        vd::STATUS_DANGER,
    );
    painter.rect(
        Rect::new(x + 9.0, cy - 6.0, 2.0, 8.0),
        vd::TEXT_PRIMARY,
        1.0,
    );
    painter.rect(
        Rect::new(x + 9.0, cy + 4.0, 2.0, 2.0),
        vd::TEXT_PRIMARY,
        1.0,
    );
    let w = painter.text(
        CONFLICT_TEXT,
        x + 30.0,
        cy + 5.0,
        ty::CAPTION,
        vd::STATUS_DANGER_TEXT,
        false,
    );
    let fx = x + 30.0 + w;
    let fw = painter.text("Fix", fx, cy + 5.0, ty::CAPTION, vd::ACCENT_CYAN, false);
    painter.rect(Rect::new(fx, cy + 9.0, fw, 1.5), vd::ACCENT_CYAN, 0.0);
    painter.hit(
        node::FIX,
        Part::Button,
        Rect::new(fx - 6.0, cy - 14.0, fw + 12.0, 28.0),
    );
    fx + fw
}

pub fn graphics_detail_rect() -> Rect {
    Rect::new(1296.0, 116.0, DESIGN_WIDTH - 1296.0 - 56.0, 868.0)
}

fn launcher_graphics(painter: &mut Painter, current_state: &SceneState) {
    painter.set_screen_origin();
    let (fw, fh) = (painter.full_w(), painter.full_h());
    painter.rect(
        Rect::new(0.0, 0.0, fw, fh),
        vd::SURFACE_VOID.with_alpha(120),
        0.0,
    );
    launcher_scrim(painter);
    top_nav(painter, 1, current_state);

    let rail = Rect::new(56.0, 116.0, 300.0, 868.0);
    painter.glass(rail, vd::GLASS_TINT_FULL, [vd::RADIUS_L; 4], 0.06);
    painter.text(
        "GRAPHICS",
        rail.x + 24.0,
        rail.y + 44.0,
        ty::OVERLINE,
        vd::TEXT_TERTIARY,
        false,
    );
    let rail_items = [
        "Presets",
        "Display",
        "Quality",
        "Frame Generation",
        "Ray Tracing",
        "Advanced",
    ];
    for (index, label) in rail_items.iter().enumerate() {
        let this_rect = Rect::new(
            rail.x + 12.0,
            rail.y + 64.0 + index as f32 * 56.0,
            rail.w - 24.0,
            48.0,
        );
        if index == 3 {
            painter.rect(this_rect, vd::SURFACE_HOVER.with_alpha(230), vd::RADIUS_S);
            painter.gradient(
                Rect::new(this_rect.x, this_rect.y + 10.0, 4.0, this_rect.h - 20.0),
                vd::SUNSET_STOPS,
                180.0,
                2.0,
            );
        }
        let color = if index == 3 {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        painter.text(
            label,
            this_rect.x + 20.0,
            this_rect.y + 31.0,
            ty::LABEL,
            color,
            false,
        );
        painter.hit(node::RAIL_BASE + index as u32, Part::Row, this_rect);
    }

    let main = Rect::new(376.0, 116.0, 900.0, 868.0);
    painter.glass(main, vd::GLASS_TINT_SHEET, [vd::RADIUS_L; 4], 0.08);
    painter.text(
        "Frame Generation",
        main.x + 32.0,
        main.y + 52.0,
        ty::TITLE_L,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.text(
        "Tuned for your display and preset.",
        main.x + 32.0,
        main.y + 82.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        false,
    );

    let sw = Rect::new(main.right() - 32.0 - 236.0, main.y + 26.0, 236.0, 44.0);
    painter.rect(sw, vd::SURFACE_BASE.with_alpha(220), vd::RADIUS_PILL);
    painter.border(sw, vd::BORDER_STRONG, 1.0, vd::RADIUS_PILL, None);
    let knob_x = spring_pos(
        SPRING_TOGGLE,
        (sw.x + 118.0) as f64,
        (sw.x + 4.0) as f64,
        current_state.t,
    );
    painter.rect(
        Rect::new(knob_x, sw.y + 4.0, 114.0, 36.0),
        vd::SURFACE_HOVER,
        vd::RADIUS_PILL,
    );
    painter.border(
        Rect::new(knob_x, sw.y + 4.0, 114.0, 36.0),
        vd::BORDER_CONTROL,
        1.0,
        vd::RADIUS_PILL,
        None,
    );
    painter.text_center(
        "Simple",
        sw.x + 61.0,
        sw.y + 28.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
    );
    painter.text_center(
        "Advanced",
        sw.x + 175.0,
        sw.y + 28.0,
        ty::LABEL,
        vd::TEXT_SECONDARY,
    );
    painter.hit(node::MODE_SWITCH, Part::Toggle, sw);

    painter.text(
        "PRESET",
        main.x + 32.0,
        main.y + 128.0,
        ty::OVERLINE,
        vd::TEXT_TERTIARY,
        false,
    );
    preset_strip(
        painter,
        main.x + 32.0,
        main.y + 142.0,
        main.w - 64.0,
        RECOMMENDED_PRESET,
    );

    let rows_top = main.y + 250.0;
    let row_h = 78.0;
    let focused = 1usize;
    let focus_y = spring_pos(
        SPRING_FOCUS,
        (rows_top) as f64,
        (rows_top + focused as f32 * row_h) as f64,
        current_state.t,
    );
    let fr = Rect::new(main.x + 16.0, focus_y, main.w - 32.0, row_h - 6.0);
    painter.rect(fr, vd::FOCUS_FILL, vd::RADIUS_M);
    painter.border(
        fr,
        vd::FOCUS_RING,
        2.0,
        vd::RADIUS_M,
        Some((vd::FOCUS_GLOW, 12.0)),
    );

    let lx = main.x + 40.0;
    let rx = main.right() - 40.0;
    let split = main.x + main.w * 0.5;
    painter.push_clip(main);
    for index in 0..6u32 {
        let this_rect = Rect::new(
            main.x + 16.0,
            rows_top + index as f32 * row_h,
            main.w - 32.0,
            row_h - 6.0,
        );
        let cy = this_rect.y + this_rect.h * 0.5;
        let identifier = node::ROW_BASE + index;
        let sub = if index as usize == focused {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        if index > 0 {
            painter.rect(
                Rect::new(lx, this_rect.y - 3.0, main.w - 80.0, 1.0),
                vd::BORDER_HAIRLINE,
                0.0,
            );
        }
        match index {
            0 => {
                painter.hit_stepper(identifier, this_rect, split);
                painter.text("Upscaler", lx, cy + 6.0, ty::LABEL, vd::TEXT_PRIMARY, false);
                stepper(painter, rx, cy, "DLSS K · Quality", sub);
            }
            1 => {
                painter.hit_row(identifier, this_rect, split);
                painter.text(
                    "Frame Generation",
                    lx,
                    cy - 4.0,
                    ty::LABEL,
                    vd::TEXT_PRIMARY,
                    false,
                );
                let w = painter.text(FG_ROW_TEXT, lx, cy + 20.0, ty::CAPTION, sub, true);
                painter.check(lx + w + 8.0, cy + 7.0, 14.0, vd::STATUS_SUCCESS);
                let pill_label = "Skodar FG 2×";
                let pw = painter.measure(pill_label, ty::LABEL, false) + 28.0;
                let pill = Rect::new(rx - 52.0 - 16.0 - pw, cy - 17.0, pw, 34.0);
                painter.border(pill, vd::ACCENT_CORAL, 1.5, vd::RADIUS_PILL, None);
                painter.text(
                    pill_label,
                    pill.x + 14.0,
                    cy + 6.0,
                    ty::LABEL,
                    vd::TEXT_PRIMARY,
                    false,
                );
                toggle(painter, rx - 52.0, cy, true, current_state, identifier);
            }
            2 => {
                painter.hit_row(identifier, this_rect, split);
                painter.text(
                    "Third-party frame limiter",
                    lx,
                    cy - 4.0,
                    ty::LABEL,
                    vd::TEXT_PRIMARY,
                    false,
                );
                conflict_badge(painter, lx, cy + 16.0);
                toggle(painter, rx - 52.0, cy, true, current_state, identifier);
            }
            3 => {
                painter.hit_row(identifier, this_rect, split);
                painter.text(
                    "Sunset grade",
                    lx,
                    cy + 6.0,
                    ty::LABEL,
                    vd::TEXT_PRIMARY,
                    false,
                );
                painter.text_right("65", rx, cy + 6.0, ty::LABEL, vd::TEXT_PRIMARY, true);
                slider(
                    painter,
                    split,
                    cy,
                    rx - 56.0 - split,
                    0.65,
                    0.5,
                    true,
                    node::SLIDER_BASE,
                );
            }
            4 => {
                painter.hit_row(identifier, this_rect, split);
                painter.text(
                    "Motion blur",
                    lx,
                    cy + 6.0,
                    ty::LABEL,
                    vd::TEXT_PRIMARY,
                    false,
                );
                toggle(painter, rx - 52.0, cy, false, current_state, identifier);
            }
            _ => {
                painter.hit_stepper(identifier, this_rect, split);
                painter.text(
                    "Ray-traced reflections",
                    lx,
                    cy + 6.0,
                    ty::LABEL,
                    vd::TEXT_PRIMARY,
                    false,
                );
                stepper(painter, rx, cy, "High", sub);
            }
        }
    }
    painter.pop_clip();

    let detail = graphics_detail_rect();
    if detail.w >= 320.0 {
        graphics_detail(painter, detail);
    }
    hint_bar(painter, &[("A", "Toggle"), ("X", "Why?"), ("B", "Back")]);
}

fn graphics_detail(painter: &mut Painter, detail: Rect) {
    painter.glass(detail, vd::GLASS_TINT_SHEET, [vd::RADIUS_L; 4], 0.08);
    let dx = detail.x + 28.0;
    let dw = detail.w - 56.0;
    painter.text(
        "SELECTED",
        dx,
        detail.y + 44.0,
        ty::OVERLINE,
        vd::TEXT_TERTIARY,
        false,
    );
    painter.text(
        "Skodar FG 2×",
        dx,
        detail.y + 82.0,
        ty::TITLE_M,
        vd::TEXT_PRIMARY,
        false,
    );
    let y = painter.wrap(
        "Generates one extra frame between each rendered frame. Input latency stays close to the base frame rate.",
        dx,
        detail.y + 118.0,
        dw,
        ty::BODY,
        vd::TEXT_SECONDARY,
    );
    let body_h = painter.wrapped_height(WHY_TEXT, dw - 40.0, ty::CAPTION);
    let reason = Rect::new(dx, y + 24.0, dw, 52.0 + body_h + 12.0);
    painter.rect(reason, vd::SURFACE_BASE.with_alpha(170), vd::RADIUS_M);
    painter.border(reason, vd::BORDER_HAIRLINE, 1.0, vd::RADIUS_M, None);
    painter.text(
        "Why?",
        reason.x + 20.0,
        reason.y + 36.0,
        ty::LABEL,
        vd::ACCENT_CYAN,
        false,
    );
    painter.hit(
        node::WHY,
        Part::Button,
        Rect::new(reason.x, reason.y, 90.0, 52.0),
    );
    painter.wrap(
        WHY_TEXT,
        reason.x + 20.0,
        reason.y + 64.0,
        reason.w - 40.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
    );
    let perf_y = reason.bottom() + 44.0;
    painter.text(
        "PERFORMANCE COST",
        dx,
        perf_y,
        ty::OVERLINE,
        vd::TEXT_TERTIARY,
        false,
    );
    let bar = Rect::new(dx, perf_y + 20.0, dw, 14.0);
    painter.rect(bar, vd::SURFACE_HOVER, vd::RADIUS_PILL);
    painter.gradient(
        Rect::new(bar.x, bar.y, bar.w * 0.18, bar.h),
        vd::SUNSET_STOPS,
        90.0,
        vd::RADIUS_PILL,
    );
    painter.text(
        "+0.9 ms GPU",
        dx,
        perf_y + 64.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        true,
    );
    painter.text_right(
        "+310 MB VRAM",
        dx + dw,
        perf_y + 64.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        true,
    );
    painter.text(
        "Low impact on PS5 Pro preset",
        dx,
        perf_y + 92.0,
        ty::CAPTION,
        vd::TEXT_TERTIARY,
        false,
    );
}

fn hint_pill(painter: &mut Painter) {
    painter.set_screen_origin();
    let w = painter.measure(HINT_PILL, ty::CAPTION, false) + 40.0;
    let this_rect = Rect::new((painter.full_w() - w) * 0.5, 28.0, w, 36.0);
    painter.rect(
        this_rect,
        vd::SURFACE_VOID.with_alpha(HUD_ALPHA),
        vd::RADIUS_PILL,
    );
    painter.border(this_rect, vd::BORDER_STRONG, 1.0, vd::RADIUS_PILL, None);
    painter.text(
        HINT_PILL,
        this_rect.x + 20.0,
        this_rect.y + 24.0,
        ty::CAPTION,
        vd::TEXT_PRIMARY,
        false,
    );
}

pub fn frame_time_samples() -> [f32; 120] {
    let mut random_seed = 0x2545_f491u32;
    array::from_fn(|i| {
        random_seed ^= random_seed << 13;
        random_seed ^= random_seed >> 17;
        random_seed ^= random_seed << 5;
        let noise = (random_seed % 1000) as f32 / 1000.0 - 0.5;
        let spike = match i {
            37 => 9.6,
            38 => 4.1,
            91 => 6.8,
            _ => 0.0,
        };
        14.5 + noise * 1.6 + (i as f32 * 0.21).sin() * 0.5 + spike
    })
}

fn pill_tag(
    painter: &mut Painter,
    x: f32,
    y: f32,
    label: &str,
    rgba: Rgba,
    background: Rgba,
) -> f32 {
    pill_tag_with_icon(painter, x, y, label, rgba, background, 0.0)
}

fn pill_tag_with_icon(
    painter: &mut Painter,
    x: f32,
    y: f32,
    label: &str,
    rgba: Rgba,
    background: Rgba,
    icon_w: f32,
) -> f32 {
    let w = painter.measure(label, ty::OVERLINE, false) + 22.0 + icon_w;
    let this_rect = Rect::new(x, y, w, 26.0);
    painter.rect(this_rect, background, vd::RADIUS_PILL);
    painter.text(label, x + 11.0, y + 18.0, ty::OVERLINE, rgba, false);
    w
}

fn full_hud(painter: &mut Painter) {
    painter.set_screen_origin();
    let panel = Rect::new(32.0, 84.0, 452.0, 360.0);
    painter.rect(panel, vd::SURFACE_VOID.with_alpha(HUD_ALPHA), vd::RADIUS_M);
    painter.border(panel, vd::BORDER_STRONG, 1.0, vd::RADIUS_M, None);
    let x = panel.x + 22.0;
    painter.text(
        "F9 · FULLGRAPH",
        x,
        panel.y + 30.0,
        ty::OVERLINE,
        vd::TEXT_SECONDARY,
        false,
    );
    painter.text(
        HUD_LINE_FPS,
        x,
        panel.y + 62.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        true,
    );
    painter.text(
        HUD_LINE_LOW,
        x,
        panel.y + 88.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        true,
    );
    painter.text(
        HUD_LINE_TIMES,
        x,
        panel.y + 112.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        true,
    );

    let graph = Rect::new(x, panel.y + 130.0, panel.w - 44.0, 120.0);
    painter.rect(graph, vd::SURFACE_BASE.with_alpha(200), vd::RADIUS_XS);
    let maximum_millis = 40.0;
    let to_y = |millis: f32| graph.bottom() - 6.0 - (millis / maximum_millis) * (graph.h - 12.0);
    for (millis, label) in [(16.67f32, "16.7"), (33.33, "33.3")] {
        let gy = to_y(millis);
        painter.rect(
            Rect::new(graph.x + 44.0, gy - 0.5, graph.w - 52.0, 1.0),
            vd::BORDER_CONTROL.with_alpha(150),
            0.0,
        );
        painter.text(
            label,
            graph.x + 6.0,
            gy + 4.0,
            ty::OVERLINE,
            vd::TEXT_SECONDARY,
            true,
        );
    }
    let samples = frame_time_samples();
    let step = (graph.w - 52.0) / 119.0;
    for index in 0..119 {
        let first = [graph.x + 44.0 + index as f32 * step, to_y(samples[index])];
        let second = [
            graph.x + 44.0 + (index + 1) as f32 * step,
            to_y(samples[index + 1]),
        ];
        let c = if samples[index].max(samples[index + 1]) > 16.67 {
            vd::STATUS_WARNING
        } else {
            vd::ACCENT_CYAN
        };
        painter.segment(first, second, 2.0, c);
    }

    let vy = graph.bottom() + 30.0;
    painter.text("VRAM", x, vy, ty::CAPTION, vd::TEXT_SECONDARY, false);
    painter.text_right(
        "9.8 / 32 GB",
        panel.right() - 22.0,
        vy,
        ty::CAPTION,
        vd::TEXT_PRIMARY,
        true,
    );
    let bar = Rect::new(x, vy + 10.0, panel.w - 44.0, 8.0);
    painter.rect(bar, vd::SURFACE_HOVER, vd::RADIUS_PILL);
    painter.rect(
        Rect::new(bar.x, bar.y, bar.w * 9.8 / 32.0, bar.h),
        vd::STATUS_INFO,
        vd::RADIUS_PILL,
    );

    let ty_ = vy + 34.0;
    let mut px = x;
    px += pill_tag(painter, px, ty_, "DLSS K", vd::ON_ACCENT, vd::ACCENT_CYAN) + 8.0;
    px += pill_tag(
        painter,
        px,
        ty_,
        "RT ON",
        vd::ON_ACCENT,
        vd::STATUS_EXPERIMENTAL,
    ) + 8.0;
    let w = pill_tag_with_icon(
        painter,
        px,
        ty_,
        "VRR",
        vd::ON_ACCENT,
        vd::STATUS_SUCCESS,
        20.0,
    );
    painter.check(px + w - 26.0, ty_ + 7.0, 12.0, vd::ON_ACCENT);
}

fn compact_hud(painter: &mut Painter) {
    painter.set_screen_origin();
    let this_rect = Rect::new(32.0, 32.0, 290.0, 64.0);
    painter.rect(
        this_rect,
        vd::SURFACE_VOID.with_alpha(HUD_ALPHA),
        vd::RADIUS_PILL,
    );
    painter.border(this_rect, vd::BORDER_STRONG, 1.0, vd::RADIUS_PILL, None);
    painter.rect(
        Rect::new(this_rect.x + 22.0, this_rect.y + 27.0, 10.0, 10.0),
        vd::STATUS_SUCCESS,
        vd::RADIUS_PILL,
    );
    painter.text(
        COMPACT_RATE,
        this_rect.x + 44.0,
        this_rect.y + 29.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        true,
    );
    painter.text(
        "Skodar 2× · 1% low 61.4",
        this_rect.x + 44.0,
        this_rect.y + 50.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        true,
    );
}

pub fn sheet_width(full_w: f32) -> f32 {
    (full_w * SHEET_FRACTION)
        .clamp(SHEET_MIN_W, SHEET_MAX_W)
        .min(full_w)
}

fn quicksheet(painter: &mut Painter, current_state: &SceneState) {
    painter.set_screen_origin();
    let (fw, fh) = (painter.full_w(), painter.full_h());
    let sw = sheet_width(fw);
    let sheet = Rect::new(fw - sw, 0.0, sw, fh);
    painter.glass(
        sheet,
        vd::GLASS_TINT_SHEET,
        [vd::RADIUS_L * 1.4, 0.0, 0.0, vd::RADIUS_L * 1.4],
        0.08,
    );
    let x = sheet.x + 40.0;
    let right = sheet.right() - 40.0;
    let nested = right - x;
    painter.text(
        "Quick Settings",
        x,
        76.0,
        ty::TITLE_L,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.text(
        PRODUCT_NAME,
        x,
        104.0,
        ty::CAPTION,
        vd::TEXT_TERTIARY,
        false,
    );

    let tabs = ["Visual", "Display", "Perf"];
    let tab_w = nested / 3.0;
    let seg = Rect::new(x, 128.0, nested, 46.0);
    painter.rect(seg, vd::SURFACE_BASE.with_alpha(200), vd::RADIUS_PILL);
    let tx = spring_pos(SPRING_FOCUS, (x + tab_w) as f64, x as f64, current_state.t);
    painter.rect(
        Rect::new(tx + 4.0, 132.0, tab_w - 8.0, 38.0),
        vd::SURFACE_HOVER,
        vd::RADIUS_PILL,
    );
    painter.gradient(
        Rect::new(tx + tab_w * 0.5 - 18.0, 165.0, 36.0, 3.0),
        vd::SUNSET_STOPS,
        90.0,
        1.5,
    );
    for (index, tab) in tabs.iter().enumerate() {
        let c = if index == 0 {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        painter.text_center(tab, x + tab_w * (index as f32 + 0.5), 158.0, ty::LABEL, c);
        painter.hit(
            node::TAB_BASE + index as u32,
            Part::Tab,
            Rect::new(x + tab_w * index as f32, 128.0, tab_w, 46.0),
        );
    }

    let sliders = [
        ("HDR Brightness", "400 nits", 0.4, 0.4),
        ("Sharpening", "0.35", 0.35, 0.25),
        ("Exposure", "+0.2 EV", 0.55, 0.5),
    ];
    let row_step = 88.0;
    for (index, (label, value, v, d)) in sliders.iter().enumerate() {
        let y = 226.0 + index as f32 * row_step;
        let table_row = Rect::new(x - 16.0, y - 30.0, nested + 32.0, 80.0);
        let focused = index == 0;
        if focused {
            painter.rect(table_row, vd::FOCUS_FILL, vd::RADIUS_M);
            painter.border(
                table_row,
                vd::FOCUS_RING,
                2.0,
                vd::RADIUS_M,
                Some((vd::FOCUS_GLOW, 12.0)),
            );
        }
        let value_color = if focused {
            vd::TEXT_PRIMARY
        } else {
            vd::TEXT_SECONDARY
        };
        let vw = painter.measure(value, ty::LABEL, true);
        painter.hit_row(
            node::QUICK_ROW_BASE + index as u32,
            Rect::new(table_row.x, table_row.y, table_row.w, 40.0),
            right - vw - 8.0,
        );
        painter.text(label, x, y, ty::LABEL, vd::TEXT_PRIMARY, false);
        painter.text_right(value, right, y, ty::LABEL, value_color, true);
        slider(
            painter,
            x,
            y + 28.0,
            nested,
            *v,
            *d,
            focused,
            node::SLIDER_BASE + index as u32 + 1,
        );
    }

    let fg_y = 226.0 + 3.0 * row_step + 12.0;
    painter.rect(
        Rect::new(x, fg_y - 24.0, nested, 1.0),
        vd::BORDER_HAIRLINE,
        0.0,
    );
    painter.text(
        "Frame Generation",
        x,
        fg_y + 16.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    let label = "Skodar FG 2×";
    let pw = painter.measure(label, ty::LABEL, false) + 30.0;
    painter.hit_row(
        node::QUICK_FG,
        Rect::new(x, fg_y - 12.0, nested, 70.0),
        right - pw,
    );
    let pill = Rect::new(right - pw, fg_y - 8.0, pw, 36.0);
    painter.gradient(
        pill,
        vd::SUNSET_STOPS,
        vd::SUNSET_ANGLE_DEG,
        vd::RADIUS_PILL,
    );
    painter.text(
        label,
        pill.x + 15.0,
        fg_y + 16.0,
        ty::LABEL,
        vd::ON_ACCENT,
        false,
    );
    painter.text(
        FG_ROW_TEXT,
        x,
        fg_y + 46.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        true,
    );

    let bar = Rect::new(sheet.x + 24.0, fh - 24.0 - 92.0, sheet.w - 48.0, 92.0);
    let cmp_y = bar.y - 36.0;
    painter.rect(
        Rect::new(x, cmp_y - 28.0, nested, 1.0),
        vd::BORDER_HAIRLINE,
        0.0,
    );
    let kw = painter.keycap("X", x, cmp_y, vd::TEXT_PRIMARY);
    painter.text(
        "Hold",
        x + kw + 10.0,
        cmp_y + 6.0,
        ty::CAPTION,
        vd::TEXT_SECONDARY,
        false,
    );
    let hw = painter.measure("Hold", ty::CAPTION, false);
    let cw = painter.text(
        "Compare with original",
        x + kw + 16.0 + hw,
        cmp_y + 6.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.hit(
        node::COMPARE,
        Part::Button,
        Rect::new(x, cmp_y - 18.0, kw + 16.0 + hw + cw, 36.0),
    );

    painter.rect(bar, vd::STATUS_WARNING.with_alpha(30), vd::RADIUS_M);
    painter.border(
        bar,
        vd::STATUS_WARNING.with_alpha(150),
        1.0,
        vd::RADIUS_M,
        None,
    );
    painter.restart_icon(bar.x + 36.0, bar.y + 46.0, 11.0, vd::STATUS_WARNING);
    painter.text(
        "Restart pending",
        bar.x + 64.0,
        bar.y + 40.0,
        ty::LABEL,
        vd::TEXT_PRIMARY,
        false,
    );
    painter.text(
        RESTART_REASON,
        bar.x + 64.0,
        bar.y + 66.0,
        ty::CAPTION,
        vd::TEXT_PRIMARY,
        false,
    );
    let bw = painter.measure("Restart", ty::LABEL, false) + 36.0;
    let button = Rect::new(bar.right() - 20.0 - bw, bar.y + 26.0, bw, 40.0);
    painter.rect(button, vd::STATUS_WARNING, vd::RADIUS_PILL);
    painter.text(
        "Restart",
        button.x + 18.0,
        button.y + 27.0,
        ty::LABEL,
        vd::ON_ACCENT,
        false,
    );
    painter.hit(node::RESTART, Part::Button, button);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hits::Hit;
    use crate::primitives::{SLOT_ALL, Stamp};

    const RESOLUTIONS: [(u32, u32); 5] = [
        (1280, 720),
        (1280, 1080),
        (1920, 1080),
        (3440, 1440),
        (3840, 2160),
    ];

    fn built(scene: Scene, w: u32, number: u32) -> FramePacket {
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        build(
            scene,
            &mut packet,
            &mut contents,
            OutputSpec::new(w, number, 1),
            1,
            &SceneState::default(),
        )
        .unwrap();
        packet
    }

    fn centre(area: Rect) -> (f32, f32) {
        (area.x + area.w * 0.5, area.y + area.h * 0.5)
    }

    #[test]
    fn every_view_string_has_glyphs_in_both_weights() {
        let text_system = TextSystem::new();
        let mut everything = vec![
            PRODUCT_NAME,
            RECOMMENDED_LABEL,
            FG_ROW_TEXT,
            CONFLICT_TEXT,
            HUD_LINE_FPS,
            HUD_LINE_LOW,
            HUD_LINE_TIMES,
            HINT_PILL,
            COMPACT_RATE,
            RESTART_REASON,
            WHY_TEXT,
        ];
        everything.extend(PRESETS.iter().flat_map(|(left, right)| [*left, *right]));
        everything.extend([
            "DLSS K · Quality",
            "3840 × 2160 · 144 Hz VRR",
            "Skodar FG 2×",
            "+310 MB VRAM",
            "9.8 / 32 GB",
        ]);
        for item in everything {
            assert!(
                text_system.missing_glyphs(item).is_empty(),
                "{item:?} misses {:?}",
                text_system.missing_glyphs(item)
            );
        }
    }

    #[test]
    fn exactly_five_presets_with_ps5_pro_recommended() {
        let names: Vec<&str> = PRESETS.iter().map(|preset| preset.0).collect();
        assert_eq!(
            names,
            [
                "Low-End PC",
                "Series S (XSS)",
                "Series X (XSX)",
                "PS5 Pro",
                "Cinematic"
            ]
        );
        assert_eq!(PRESETS[RECOMMENDED_PRESET].0, "PS5 Pro");
    }

    #[test]
    fn fixtures_mark_estimates_and_name_a_start_only_setting() {
        assert!(COMPACT_RATE.starts_with('~'));
        assert!(FG_ROW_TEXT.contains("~138"));
        assert!(HUD_LINE_FPS.contains("~138"));
        assert!(RESTART_REASON.starts_with(RESTART_SETTING));
        assert!(!RESTART_REASON.contains("HDR"));
    }

    #[test]
    fn scenes_fit_their_budgets_and_scale_with_resolution() {
        for scene in Scene::ALL {
            let built_result = built(scene, 1920, 1080);
            let result = built(scene, 3840, 2160);
            assert_eq!(
                built_result.quads().len(),
                result.quads().len(),
                "{scene:?}"
            );
            assert!(
                built_result.quads().len() < 2048,
                "{scene:?} {}",
                built_result.quads().len()
            );
            assert!(built_result.glass().len() <= crate::primitives::MAX_GLASS);
            assert!(built_result.slot_mask() != 0);
        }
    }

    #[test]
    fn every_layout_stays_on_screen_with_non_negative_geometry() {
        for scene in Scene::ALL {
            for (w, h) in RESOLUTIONS {
                let built_result = built(scene, w, h);
                for item in built_result.quads() {
                    if item.kind() != Kind::SparklineSeg {
                        assert!(
                            item.rect[2] >= item.rect[0] && item.rect[3] >= item.rect[1],
                            "{scene:?} {w}x{h} {:?}",
                            item.rect
                        );
                    }
                }
                for hit in built_result.hits().iter() {
                    let this_rect = hit.rect;
                    assert!(
                        this_rect.w >= 0.0 && this_rect.h >= 0.0,
                        "{scene:?} {w}x{h} {hit:?}"
                    );
                    assert!(
                        this_rect.x >= -1.0
                            && this_rect.y >= -1.0
                            && this_rect.right() <= w as f32 + 1.0
                            && this_rect.bottom() <= h as f32 + 1.0,
                        "{scene:?} {w}x{h} {hit:?}"
                    );
                }
                for item in built_result.glass() {
                    assert!(item.rect[2] > item.rect[0] && item.rect[3] > item.rect[1]);
                }
            }
        }
    }

    #[test]
    fn launcher_uses_a_centred_safe_area_on_ultrawide() {
        let built_result = built(Scene::LauncherGraphics, 3440, 1440);
        let amount: f32 = 1440.0 / 1080.0;
        let ox = (3440.0 / amount - 1920.0) * 0.5;
        let play = built_result
            .hits()
            .iter()
            .find(|item| item.node == node::NAV_BASE)
            .unwrap();
        assert!(
            (play.rect.x - ((440.0 + ox) * amount).round()).abs() <= 1.0,
            "{:?}",
            play.rect
        );
        let detail = graphics_detail_rect();
        assert!(detail.w > 0.0);
        let p720 = built(Scene::LauncherGraphics, 1280, 1080);
        let glass_right = p720.glass().iter().map(|item| item.rect[2]).max().unwrap();
        assert!(glass_right <= 1280);
        assert_eq!(p720.glass().len(), 3);
    }

    #[test]
    fn quicksheet_glass_is_clamped_and_anchored_right() {
        let built_result = built(Scene::IngameQuicksheetHud, 3840, 2160);
        assert_eq!(built_result.glass().len(), 1);
        assert_eq!(built_result.glass()[0].rect, [2496, 0, 3840, 2160]);
        let uw = built(Scene::IngameQuicksheetHud, 3440, 1440);
        let amount: f32 = 1440.0 / 1080.0;
        assert_eq!(uw.glass()[0].rect[2], 3440);
        assert_eq!(
            uw.glass()[0].rect[0],
            (3440.0 - (SHEET_MAX_W * amount)).round() as i32
        );
        assert_eq!(sheet_width(1000.0), SHEET_MIN_W);
        let compact = built(Scene::IngameCompactHud, 3840, 2160);
        assert!(compact.glass().is_empty());
    }

    #[test]
    fn boot_hint_is_hidden_while_the_quick_sheet_is_open() {
        let mut contents = TextSystem::new();
        let qs = built(Scene::IngameQuicksheetHud, 1920, 1080);
        assert_eq!(qs.slot_mask(), SLOT_CORNER | SLOT_MIDDLE);
        let compact = built(Scene::IngameCompactHud, 1920, 1080);
        assert_eq!(compact.slot_mask(), SLOT_CORNER | SLOT_TOP);
        let hint_w = contents.measure(HINT_PILL, Weight::Regular, 15.0, false);
        assert!(hint_w > 0.0);
    }

    fn hit_at(frame_packet: &FramePacket, x: f32, y: f32) -> Option<Hit> {
        frame_packet
            .hits()
            .test(x, y, frame_packet.stamp(), SLOT_ALL)
    }

    #[test]
    fn hit_map_is_recorded_in_the_draw_pass_and_bound_to_its_stamp() {
        let built_result = built(Scene::LauncherGraphics, 1920, 1080);
        let fix = built_result
            .hits()
            .iter()
            .find(|item| item.node == node::FIX)
            .expect("fix link hit");
        let (cx, cy) = centre(fix.rect);
        assert_eq!(
            hit_at(&built_result, cx, cy).map(|item| item.node),
            Some(node::FIX)
        );
        let slider = built_result
            .hits()
            .iter()
            .find(|item| item.part == Part::SliderTrack)
            .unwrap();
        assert_eq!(
            hit_at(&built_result, slider.rect.x + 1.0, slider.rect.y + 1.0).map(|item| item.part),
            Some(Part::SliderTrack)
        );
        let following = Stamp {
            revision: built_result.stamp().revision + 1,
            ..built_result.stamp()
        };
        assert!(
            built_result
                .hits()
                .test(cx, cy, following, SLOT_ALL)
                .is_none()
        );
        let other_epoch = Stamp {
            epoch: built_result.stamp().epoch + 1,
            ..built_result.stamp()
        };
        assert!(
            built_result
                .hits()
                .test(cx, cy, other_epoch, SLOT_ALL)
                .is_none()
        );
    }

    #[test]
    fn every_launcher_toggle_emits_a_toggle_hit() {
        for (w, h) in RESOLUTIONS {
            let built_result = built(Scene::LauncherGraphics, w, h);
            for table_row in [1u32, 2, 4] {
                assert!(
                    built_result
                        .hits()
                        .iter()
                        .any(|item| item.node == node::ROW_BASE + table_row
                            && item.part == Part::Toggle),
                    "row {table_row} at {w}x{h}"
                );
                let hits_result = built_result
                    .hits()
                    .iter()
                    .find(|item| {
                        item.node == node::ROW_BASE + table_row && item.part == Part::Toggle
                    })
                    .unwrap();
                let (cx, cy) = centre(hits_result.rect);
                assert_eq!(
                    hit_at(&built_result, cx, cy).map(|item| item.part),
                    Some(Part::Toggle)
                );
            }
        }
    }

    #[test]
    fn stepper_rows_split_into_disjoint_value_halves() {
        let built_result = built(Scene::LauncherGraphics, 1920, 1080);
        for table_row in [0u32, 5] {
            let identifier = node::ROW_BASE + table_row;
            let this_rect = built_result
                .hits()
                .iter()
                .find(|item| item.node == identifier && item.part == Part::StepLeft)
                .unwrap()
                .rect;
            let r = built_result
                .hits()
                .iter()
                .find(|item| item.node == identifier && item.part == Part::StepRight)
                .unwrap()
                .rect;
            assert_eq!(this_rect.right(), r.x);
            assert_eq!(
                hit_at(&built_result, this_rect.right() - 0.5, this_rect.y + 1.0)
                    .map(|item| item.part),
                Some(Part::StepLeft)
            );
            assert_eq!(
                hit_at(&built_result, r.x, r.y + 1.0).map(|item| item.part),
                Some(Part::StepRight)
            );
            assert!(
                !built_result
                    .hits()
                    .iter()
                    .any(|item| item.node == identifier && item.part == Part::Value)
            );
        }
    }

    #[test]
    fn quick_sheet_rows_hit_on_label_value_knob_and_padded_track() {
        for (w, h) in RESOLUTIONS {
            let built_result = built(Scene::IngameQuicksheetHud, w, h);
            for index in 0..3u32 {
                let label = built_result
                    .hits()
                    .iter()
                    .find(|item| {
                        item.node == node::QUICK_ROW_BASE + index && item.part == Part::Label
                    })
                    .unwrap();
                let (cx, cy) = centre(label.rect);
                assert_eq!(
                    hit_at(&built_result, cx, cy).map(|item| (item.node, item.part)),
                    Some((node::QUICK_ROW_BASE + index, Part::Label)),
                    "{w}x{h}"
                );
                let value = built_result
                    .hits()
                    .iter()
                    .find(|item| {
                        item.node == node::QUICK_ROW_BASE + index && item.part == Part::Value
                    })
                    .unwrap();
                let (vx, vy) = centre(value.rect);
                assert_eq!(
                    hit_at(&built_result, vx, vy).map(|item| item.part),
                    Some(Part::Value)
                );
                let knob = built_result
                    .hits()
                    .iter()
                    .find(|item| {
                        item.node == node::SLIDER_BASE + 1 + index && item.part == Part::SliderKnob
                    })
                    .unwrap();
                let (kx, ky) = centre(knob.rect);
                assert_eq!(
                    hit_at(&built_result, kx, knob.rect.y + 0.5).map(|item| item.node),
                    Some(node::SLIDER_BASE + 1 + index)
                );
                assert_eq!(
                    hit_at(&built_result, kx, ky).map(|item| item.part),
                    Some(Part::SliderKnob)
                );
                let track = built_result
                    .hits()
                    .iter()
                    .find(|item| {
                        item.node == node::SLIDER_BASE + 1 + index && item.part == Part::SliderTrack
                    })
                    .unwrap();
                assert_eq!(
                    hit_at(&built_result, track.rect.x + 0.5, track.rect.y + 0.5)
                        .map(|item| item.part),
                    Some(Part::SliderTrack)
                );
            }
        }
    }

    #[test]
    fn hidden_slot_hits_never_answer() {
        let built_result = built(Scene::IngameQuicksheetHud, 1920, 1080);
        let restart = built_result
            .hits()
            .iter()
            .find(|item| item.node == node::RESTART)
            .unwrap();
        let (cx, cy) = centre(restart.rect);
        assert!(
            built_result
                .hits()
                .test(cx, cy, built_result.stamp(), SLOT_MIDDLE)
                .is_some()
        );
        assert!(
            built_result
                .hits()
                .test(cx, cy, built_result.stamp(), SLOT_CORNER)
                .is_none()
        );
    }

    #[test]
    fn clip_stack_is_bounded_and_never_panics() {
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        packet.reset(OutputSpec::new(640, 360, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        painter.begin_slot(SLOT_MIDDLE);
        for _ in 0..MAX_CLIP_DEPTH {
            painter.push_clip(Rect::new(0.0, 0.0, 100.0, 100.0));
        }
        assert_eq!(painter.error(), None);
        painter.push_clip(Rect::new(0.0, 0.0, 100.0, 100.0));
        assert_eq!(painter.error(), Some(PacketError::ClipDepth));
        let mut packet = FramePacket::with_capacity();
        packet.reset(OutputSpec::new(640, 360, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        painter.pop_clip();
        assert_eq!(painter.error(), Some(PacketError::ClipUnderflow));
    }

    #[test]
    fn glass_on_an_unvalidated_huge_output_never_panics() {
        let mut contents = TextSystem::new();
        for (w, h) in [(u32::MAX, u32::MAX), (1 << 31, 360), (640, 1 << 31)] {
            let mut packet = FramePacket::with_capacity();
            packet.reset(OutputSpec::new(w, h, 1), 1);
            let mut p = Painter::new(&mut packet, &mut contents);
            p.begin_slot(SLOT_MIDDLE);
            p.glass(
                Rect::new(-40.0, -40.0, 400.0, 200.0),
                vd::GLASS_TINT_FULL,
                [8.0; 4],
                1.0,
            );
            assert!(
                matches!(p.error(), None | Some(PacketError::GlassOutside { .. })),
                "{w}x{h}"
            );
            assert!(
                packet
                    .glass()
                    .iter()
                    .all(|item| item.rect[0] >= 0 && item.rect[1] >= 0)
            );
        }
    }

    #[test]
    fn clip_table_exhaustion_through_the_painter_is_an_error() {
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        packet.reset(OutputSpec::new(640, 360, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        painter.begin_slot(SLOT_MIDDLE);
        for _ in 0..crate::primitives::MAX_CLIPS {
            painter.push_clip(Rect::new(0.0, 0.0, 10.0, 10.0));
            painter.pop_clip();
        }
        assert_eq!(painter.error(), Some(PacketError::ClipsFull));
    }

    #[test]
    fn quad_exhaustion_through_the_painter_is_an_error_not_a_panic() {
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        packet.reset(OutputSpec::new(640, 360, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        painter.begin_slot(SLOT_MIDDLE);
        for _ in 0..crate::primitives::MAX_QUADS + 3 {
            painter.rect(Rect::new(0.0, 0.0, 1.0, 1.0), vd::TEXT_PRIMARY, 0.0);
        }
        assert_eq!(painter.error(), Some(PacketError::QuadsFull));
        assert_eq!(packet.quads().len(), crate::primitives::MAX_QUADS);
    }

    #[test]
    fn atlas_exhaustion_through_the_painter_draws_replacements() {
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        packet.reset(OutputSpec::new(3840, 2160, 1), 1);
        let mut painter = Painter::new(&mut packet, &mut contents);
        painter.begin_slot(SLOT_MIDDLE);
        let glyphs: String = ('!'..='~').collect();
        let mut size = 30.0;
        for _ in 0..40 {
            painter.text(
                &glyphs,
                0.0,
                200.0,
                TypeToken {
                    size,
                    line: size,
                    semibold: true,
                },
                vd::TEXT_PRIMARY,
                false,
            );
            size += 9.0;
        }
        assert_eq!(painter.error(), None);
        assert!(contents.overflowed());
        let rep = contents.atlas().replacement_uv();
        assert!(packet.quads().iter().any(|item| item.uv == rep));
    }

    #[test]
    fn multi_dpi_rebuilds_start_a_new_atlas_generation() {
        let mut contents = TextSystem::new();
        let mut packet = FramePacket::with_capacity();
        build(
            Scene::LauncherHome,
            &mut packet,
            &mut contents,
            OutputSpec::new(1920, 1080, 1),
            1,
            &SceneState::default(),
        )
        .unwrap();
        let g0 = packet.atlas_generation();
        build(
            Scene::LauncherHome,
            &mut packet,
            &mut contents,
            OutputSpec::new(2400, 1350, 2),
            2,
            &SceneState::default(),
        )
        .unwrap();
        assert_eq!(packet.atlas_generation(), g0 + 1);
        build(
            Scene::LauncherHome,
            &mut packet,
            &mut contents,
            OutputSpec::new(2400, 1350, 2),
            3,
            &SceneState::default(),
        )
        .unwrap();
        assert_eq!(packet.atlas_generation(), g0 + 1);
    }
}

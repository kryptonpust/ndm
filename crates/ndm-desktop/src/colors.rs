//! Palette (generated, plain integers) to GPUI colours.

use gpui_kit::{Hsla, Rgba, rgb};

use crate::theme::{Palette, ShadowLayer};
use ndm_view::{FileKind, Tone};

/// A palette as GPUI colours.
#[derive(Clone, Copy)]
pub struct Colors {
    pub surface0: Hsla,
    pub surface1: Hsla,
    pub surface2: Hsla,
    pub line: Hsla,
    pub line_strong: Hsla,
    pub ink: Hsla,
    pub ink_muted: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub accent_soft: Hsla,
    pub peer: Hsla,
    pub ok: Hsla,
    pub warn: Hsla,
    pub warn_soft: Hsla,
    pub danger: Hsla,
    pub danger_soft: Hsla,
    kinds: [Hsla; 10],
    pub scrim: Hsla,
}

fn c(v: u32) -> Hsla {
    rgb(v).into()
}

/// 0xRRGGBB plus alpha.
pub fn with_alpha(v: u32, a: f32) -> Hsla {
    let r = Rgba {
        r: ((v >> 16) & 0xff) as f32 / 255.0,
        g: ((v >> 8) & 0xff) as f32 / 255.0,
        b: (v & 0xff) as f32 / 255.0,
        a,
    };
    r.into()
}

/// The same colour, see-through.
pub fn with_opacity(c: Hsla, a: f32) -> Hsla {
    Hsla { a, ..c }
}

/// Fields, selections and scrollbars of the component library in our colours.
pub fn apply_to_components(c: &Colors, cx: &mut gpui_kit::App) {
    gpui_kit::component::Theme::update(cx, |t| {
        t.radius = gpui_kit::px(crate::theme::RADIUS_SM);
        t.colors.background = c.surface1;
        t.colors.foreground = c.ink;
        t.colors.muted = c.surface2;
        t.colors.muted_foreground = c.ink_muted;
        t.colors.border = c.line;
        // On dark grounds the library fills fields with a part of this colour too.
        t.colors.input = if t.is_dark() {
            with_opacity(c.line_strong, 0.55)
        } else {
            c.line_strong
        };
        t.colors.ring = c.accent;
        t.colors.caret = c.accent;
        t.colors.primary = c.accent;
        t.colors.primary_foreground = c.on_accent;
        t.colors.selection = with_opacity(c.accent, 0.28);
        t.colors.scrollbar = gpui_kit::transparent_black();
        t.colors.scrollbar_thumb = with_opacity(c.line_strong, 0.5);
        t.colors.scrollbar_thumb_hover = c.line_strong;
    });
}

impl Colors {
    pub fn new(p: &Palette, dark: bool) -> Self {
        Self {
            surface0: c(p.surface_0),
            surface1: c(p.surface_1),
            surface2: c(p.surface_2),
            line: c(p.line),
            line_strong: c(p.line_strong),
            ink: c(p.ink),
            ink_muted: c(p.ink_muted),
            accent: c(p.accent),
            on_accent: c(p.on_accent),
            accent_soft: c(p.accent_soft),
            peer: c(p.peer),
            ok: c(p.ok),
            warn: c(p.warn),
            warn_soft: c(p.warn_soft),
            danger: c(p.danger),
            danger_soft: c(p.danger_soft),
            kinds: [
                p.kind_video,
                p.kind_audio,
                p.kind_image,
                p.kind_document,
                p.kind_archive,
                p.kind_disc,
                p.kind_app,
                p.kind_model,
                p.kind_folder,
                p.kind_other,
            ]
            .map(c),
            // The mockups' scrim (not a token): ink at 32 % on light, black at 60 % on dark.
            scrim: if dark {
                with_alpha(0x000000, 0.6)
            } else {
                with_alpha(0x18181a, 0.32)
            },
        }
    }

    pub fn tone(&self, t: Tone) -> Hsla {
        match t {
            Tone::Muted => self.ink_muted,
            Tone::Normal => self.ink,
            Tone::Peer => self.peer,
            Tone::Ok => self.ok,
            Tone::Warn => self.warn,
            Tone::Danger => self.danger,
        }
    }

    /// Colour of a file kind's tile.
    pub fn kind(&self, k: FileKind) -> Hsla {
        self.kinds[match k {
            FileKind::Video => 0,
            FileKind::Audio => 1,
            FileKind::Image => 2,
            FileKind::Document => 3,
            FileKind::Archive => 4,
            FileKind::Disc => 5,
            FileKind::App => 6,
            FileKind::Model => 7,
            FileKind::Folder => 8,
            FileKind::Other => 9,
        }]
    }

    pub fn who(&self, w: ndm_view::Who) -> Hsla {
        match w {
            ndm_view::Who::This => self.accent,
            ndm_view::Who::Peer => self.peer,
            ndm_view::Who::Waiting => self.line_strong,
        }
    }
}

/// Shadow layers as GPUI shadows.
pub fn shadows(layers: &[ShadowLayer]) -> Vec<gpui_kit::BoxShadow> {
    layers
        .iter()
        .map(|l| gpui_kit::BoxShadow {
            color: with_alpha(l.color, l.alpha),
            offset: gpui_kit::point(gpui_kit::px(l.x), gpui_kit::px(l.y)),
            blur_radius: gpui_kit::px(l.blur),
            spread_radius: gpui_kit::px(l.spread),
            inset: false,
        })
        .collect()
}

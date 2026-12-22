#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn hex(number: u32) -> Self {
        Self {
            r: (number >> 16) as u8,
            g: (number >> 8) as u8,
            b: number as u8,
            a: 255,
        }
    }

    pub const fn with_alpha(self, number: u8) -> Self {
        Self { a: number, ..self }
    }

    pub fn alpha(self, amount: f32) -> Self {
        Self {
            a: (amount.clamp(0.0, 1.0) * 255.0).round() as u8,
            ..self
        }
    }

    pub const fn pack(self) -> u32 {
        self.r as u32 | (self.g as u32) << 8 | (self.b as u32) << 16 | (self.a as u32) << 24
    }

    pub const fn unpack(number: u32) -> Self {
        Self {
            r: number as u8,
            g: (number >> 8) as u8,
            b: (number >> 16) as u8,
            a: (number >> 24) as u8,
        }
    }

    pub fn mix_srgb(self, rgba: Rgba, amount: f32) -> Rgba {
        let callback = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
        Rgba {
            r: callback(self.r, rgba.r),
            g: callback(self.g, rgba.g),
            b: callback(self.b, rgba.b),
            a: callback(self.a, rgba.a),
        }
    }

    pub fn relative_luminance(self) -> f64 {
        let callback = |number: u8| srgb_to_linear_f64(number as f64 / 255.0);
        0.2126 * callback(self.r) + 0.7152 * callback(self.g) + 0.0722 * callback(self.b)
    }
}

pub fn srgb_to_linear_f64(amount: f64) -> f64 {
    if amount <= 0.04045 {
        amount / 12.92
    } else {
        ((amount + 0.055) / 1.055).powf(2.4)
    }
}

pub fn contrast_ratio(rgba: Rgba, this_rgba: Rgba) -> f64 {
    let (la, lb) = (rgba.relative_luminance(), this_rgba.relative_luminance());
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

pub mod vd {
    use super::Rgba;

    pub const SURFACE_VOID: Rgba = Rgba::hex(0x07060B);
    pub const SURFACE_BASE: Rgba = Rgba::hex(0x0D0B14);
    pub const SURFACE_RAISED: Rgba = Rgba::hex(0x15121F);
    pub const SURFACE_OVERLAY: Rgba = Rgba::hex(0x1D1929);
    pub const SURFACE_HOVER: Rgba = Rgba::hex(0x262136);

    pub const TEXT_PRIMARY: Rgba = Rgba::hex(0xF7F2EE);
    pub const TEXT_SECONDARY: Rgba = Rgba::hex(0xBDB4C8);
    pub const TEXT_TERTIARY: Rgba = Rgba::hex(0x958CA3);
    pub const TEXT_DISABLED: Rgba = Rgba::hex(0x6A6377);

    pub const BORDER_HAIRLINE: Rgba = Rgba::hex(0x2E2840);
    pub const BORDER_STRONG: Rgba = Rgba::hex(0x4A4160);
    pub const BORDER_CONTROL: Rgba = Rgba::hex(0x756B8C);
    pub const BORDER_CONTROL_GLASS: Rgba = Rgba::hex(0x8A80A0);

    pub const FOCUS_RING: Rgba = Rgba::hex(0x5EEAF4);

    pub const ACCENT_SUNSET: Rgba = Rgba::hex(0xFFA27A);
    pub const ACCENT_CORAL: Rgba = Rgba::hex(0xFF7F8E);
    pub const ACCENT_MAGENTA: Rgba = Rgba::hex(0xFF5FA2);
    pub const ACCENT_CYAN: Rgba = Rgba::hex(0x4FE3F0);
    pub const ON_ACCENT: Rgba = Rgba::hex(0x14090C);

    pub const SUNSET_STOPS: [Rgba; 3] = [ACCENT_SUNSET, ACCENT_CORAL, ACCENT_MAGENTA];
    pub const SUNSET_ANGLE_DEG: f32 = 135.0;

    pub const STATUS_SUCCESS: Rgba = Rgba::hex(0x3DDC97);
    pub const STATUS_INFO: Rgba = Rgba::hex(0x6CB8FF);
    pub const STATUS_WARNING: Rgba = Rgba::hex(0xFFC24B);
    pub const STATUS_DANGER: Rgba = Rgba::hex(0xFF4D5E);
    pub const STATUS_DANGER_TEXT: Rgba = Rgba::hex(0xFF7A86);
    pub const STATUS_EXPERIMENTAL: Rgba = Rgba::hex(0xB79CFF);

    pub const GLASS_DIM: f32 = 0.35;
    pub const GLASS_TINT_SHEET: Rgba = Rgba {
        r: 0x15,
        g: 0x12,
        b: 0x1F,
        a: 219,
    };
    pub const GLASS_TINT_FULL: Rgba = Rgba {
        r: 0x0D,
        g: 0x0B,
        b: 0x14,
        a: 219,
    };
    pub const GLASS_TINT_ALPHA: f32 = 0.86;
    pub const GLASS_EDGE: Rgba = Rgba {
        r: 255,
        g: 255,
        b: 255,
        a: 20,
    };
    pub const GLASS_WORST_CASE: Rgba = Rgba::hex(0x292732);
    pub const SHEEN_MIN: f32 = 0.04;
    pub const SHEEN_MAX: f32 = 0.10;
    pub const FOCUS_FILL: Rgba = Rgba {
        r: 94,
        g: 234,
        b: 244,
        a: 26,
    };
    pub const FOCUS_GLOW: Rgba = Rgba {
        r: 94,
        g: 234,
        b: 244,
        a: 89,
    };
    pub const PLAY_GLOW: Rgba = Rgba {
        r: 255,
        g: 95,
        b: 162,
        a: 89,
    };

    pub const RADIUS_XS: f32 = 6.0;
    pub const RADIUS_S: f32 = 10.0;
    pub const RADIUS_M: f32 = 14.0;
    pub const RADIUS_L: f32 = 20.0;
    pub const RADIUS_PILL: f32 = 999.0;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringToken {
    pub name: &'static str,
    pub k: f64,
    pub zeta: f64,
}

pub const SPRING_FOCUS: SpringToken = SpringToken {
    name: "vd.spring.focus",
    k: 1400.0,
    zeta: 1.0,
};
pub const SPRING_SNAP: SpringToken = SpringToken {
    name: "vd.spring.snap",
    k: 900.0,
    zeta: 0.82,
};
pub const SPRING_TOGGLE: SpringToken = SpringToken {
    name: "vd.spring.toggle",
    k: 1000.0,
    zeta: 0.70,
};
pub const SPRING_SHEET: SpringToken = SpringToken {
    name: "vd.spring.sheet",
    k: 380.0,
    zeta: 0.90,
};
pub const SPRING_TOAST: SpringToken = SpringToken {
    name: "vd.spring.toast",
    k: 520.0,
    zeta: 0.72,
};
pub const SPRING_PAGE: SpringToken = SpringToken {
    name: "vd.spring.page",
    k: 260.0,
    zeta: 1.0,
};
pub const SPRING_GENTLE: SpringToken = SpringToken {
    name: "vd.spring.gentle",
    k: 170.0,
    zeta: 1.0,
};

pub const SPRINGS: [SpringToken; 7] = [
    SPRING_FOCUS,
    SPRING_SNAP,
    SPRING_TOGGLE,
    SPRING_SHEET,
    SPRING_TOAST,
    SPRING_PAGE,
    SPRING_GENTLE,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TypeToken {
    pub size: f32,
    pub line: f32,
    pub semibold: bool,
}

pub mod ty {
    use super::TypeToken;

    pub const DISPLAY: TypeToken = TypeToken {
        size: 48.0,
        line: 52.0,
        semibold: true,
    };
    pub const TITLE_L: TypeToken = TypeToken {
        size: 28.0,
        line: 34.0,
        semibold: true,
    };
    pub const TITLE_M: TypeToken = TypeToken {
        size: 21.0,
        line: 28.0,
        semibold: true,
    };
    pub const LABEL: TypeToken = TypeToken {
        size: 17.0,
        line: 24.0,
        semibold: true,
    };
    pub const BODY: TypeToken = TypeToken {
        size: 16.0,
        line: 24.0,
        semibold: false,
    };
    pub const CAPTION: TypeToken = TypeToken {
        size: 15.0,
        line: 20.0,
        semibold: false,
    };
    pub const OVERLINE: TypeToken = TypeToken {
        size: 13.0,
        line: 16.0,
        semibold: true,
    };

    pub const TV_DISPLAY: TypeToken = TypeToken {
        size: 72.0,
        line: 76.0,
        semibold: true,
    };
    pub const TV_TITLE_L: TypeToken = TypeToken {
        size: 44.0,
        line: 50.0,
        semibold: true,
    };
    pub const TV_TITLE_M: TypeToken = TypeToken {
        size: 34.0,
        line: 40.0,
        semibold: true,
    };
    pub const TV_LABEL: TypeToken = TypeToken {
        size: 30.0,
        line: 36.0,
        semibold: true,
    };
    pub const TV_BODY: TypeToken = TypeToken {
        size: 28.0,
        line: 36.0,
        semibold: false,
    };
    pub const TV_CAPTION: TypeToken = TypeToken {
        size: 28.0,
        line: 34.0,
        semibold: false,
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_04_hex_values_are_exact() {
        assert_eq!(vd::SURFACE_VOID, Rgba::hex(0x07060B));
        assert_eq!(vd::SURFACE_BASE, Rgba::hex(0x0D0B14));
        assert_eq!(vd::SURFACE_RAISED, Rgba::hex(0x15121F));
        assert_eq!(vd::SURFACE_OVERLAY, Rgba::hex(0x1D1929));
        assert_eq!(vd::TEXT_PRIMARY, Rgba::hex(0xF7F2EE));
        assert_eq!(vd::TEXT_SECONDARY, Rgba::hex(0xBDB4C8));
        assert_eq!(vd::TEXT_TERTIARY, Rgba::hex(0x958CA3));
        assert_eq!(vd::BORDER_CONTROL, Rgba::hex(0x756B8C));
        assert_eq!(vd::FOCUS_RING, Rgba::hex(0x5EEAF4));
        assert_eq!(
            vd::SUNSET_STOPS,
            [
                Rgba::hex(0xFFA27A),
                Rgba::hex(0xFF7F8E),
                Rgba::hex(0xFF5FA2)
            ]
        );
        assert_eq!(vd::ON_ACCENT, Rgba::hex(0x14090C));
        assert_eq!(
            [
                vd::STATUS_SUCCESS,
                vd::STATUS_INFO,
                vd::STATUS_WARNING,
                vd::STATUS_DANGER,
                vd::STATUS_EXPERIMENTAL
            ],
            [
                Rgba::hex(0x3DDC97),
                Rgba::hex(0x6CB8FF),
                Rgba::hex(0xFFC24B),
                Rgba::hex(0xFF4D5E),
                Rgba::hex(0xB79CFF)
            ]
        );
    }

    #[test]
    fn glass_tint_alpha_is_086() {
        assert_eq!(
            (vd::GLASS_TINT_ALPHA * 255.0).round() as u8,
            vd::GLASS_TINT_SHEET.a
        );
    }

    #[test]
    fn spring_tokens_match_report_05() {
        let table: Vec<(f64, f64)> = SPRINGS
            .iter()
            .map(|spring| (spring.k, spring.zeta))
            .collect();
        assert_eq!(
            table,
            vec![
                (1400.0, 1.0),
                (900.0, 0.82),
                (1000.0, 0.70),
                (380.0, 0.90),
                (520.0, 0.72),
                (260.0, 1.0),
                (170.0, 1.0)
            ]
        );
    }

    #[test]
    fn report_04_contrast_claims_hold() {
        let raised = vd::SURFACE_RAISED;
        assert!((contrast_ratio(vd::TEXT_PRIMARY, raised) - 16.60).abs() < 0.05);
        assert!((contrast_ratio(vd::TEXT_TERTIARY, raised) - 5.76).abs() < 0.05);
        assert!((contrast_ratio(vd::TEXT_TERTIARY, vd::GLASS_WORST_CASE) - 4.58).abs() < 0.05);
        assert!(contrast_ratio(vd::ON_ACCENT, vd::ACCENT_MAGENTA) > 6.8);
    }

    #[test]
    fn pack_round_trips() {
        let rgba = Rgba {
            r: 1,
            g: 2,
            b: 3,
            a: 4,
        };
        assert_eq!(Rgba::unpack(rgba.pack()), rgba);
        assert_eq!(rgba.pack(), 0x04030201);
    }
}

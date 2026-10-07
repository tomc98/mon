use ratatui::style::{Color, Modifier, Style};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn c(self) -> Color {
        Color::Rgb(self.0, self.1, self.2)
    }
    pub fn mix(self, o: Rgb, t: f32) -> Rgb {
        let l = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb(l(self.0, o.0), l(self.1, o.1), l(self.2, o.2))
    }
}

pub const BG: Rgb = Rgb(7, 6, 15);
pub const PANEL: Rgb = Rgb(10, 9, 22);
pub const CHART_BG: Rgb = Rgb(9, 8, 20);
pub const GRID: Rgb = Rgb(30, 25, 58);
pub const LINE: Rgb = Rgb(48, 40, 92);
pub const TEXT: Rgb = Rgb(205, 203, 236);
pub const MUTED: Rgb = Rgb(112, 106, 156);
pub const FAINT: Rgb = Rgb(66, 60, 104);
pub const CYAN: Rgb = Rgb(0, 240, 255);
pub const MAGENTA: Rgb = Rgb(255, 42, 109);
pub const YELLOW: Rgb = Rgb(252, 238, 10);
pub const GREEN: Rgb = Rgb(5, 255, 161);
pub const ORANGE: Rgb = Rgb(255, 140, 26);
pub const PURPLE: Rgb = Rgb(185, 103, 255);
pub const RED: Rgb = Rgb(255, 51, 85);
pub const BLUE: Rgb = Rgb(61, 123, 255);

pub fn s(fg: Rgb) -> Style {
    Style::default().fg(fg.c()).bg(BG.c())
}

pub fn sp(fg: Rgb) -> Style {
    Style::default().fg(fg.c()).bg(PANEL.c())
}

pub fn chip(bg: Rgb) -> Style {
    Style::default().fg(BG.c()).bg(bg.c()).add_modifier(Modifier::BOLD)
}

pub fn bold(st: Style) -> Style {
    st.add_modifier(Modifier::BOLD)
}

/// Neon heat scale: deep violet -> cyan -> green -> yellow -> magenta/red.
pub fn heat(v: f64) -> Rgb {
    let stops = [
        (0.0, Rgb(22, 18, 48)),
        (0.08, Rgb(40, 30, 110)),
        (0.25, Rgb(0, 150, 255)),
        (0.45, CYAN),
        (0.6, GREEN),
        (0.78, YELLOW),
        (0.9, ORANGE),
        (1.0, MAGENTA),
    ];
    let v = v.clamp(0.0, 1.0);
    for w in stops.windows(2) {
        let (a, ca) = w[0];
        let (b, cb) = w[1];
        if v <= b {
            return ca.mix(cb, ((v - a) / (b - a)) as f32);
        }
    }
    MAGENTA
}

pub fn level(pct: f64) -> Rgb {
    if pct >= 90.0 {
        MAGENTA
    } else if pct >= 75.0 {
        ORANGE
    } else if pct >= 50.0 {
        YELLOW
    } else {
        CYAN
    }
}

pub const PALETTE: [Rgb; 10] = [
    CYAN,
    MAGENTA,
    YELLOW,
    GREEN,
    PURPLE,
    ORANGE,
    BLUE,
    Rgb(255, 110, 199),
    Rgb(120, 255, 240),
    Rgb(200, 255, 80),
];

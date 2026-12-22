//! Colors. They carry meaning only: methods, statuses, and lilac for "you are here".

use opentui::prelude::*;

pub const DARK: Theme = Theme {
    background: Color::hex(0x1b1e28),
    surface: Color::hex(0x232735),
    foreground: Color::hex(0xd9deeb),
    muted: Color::hex(0x8791ad),
    accent: Color::hex(0xb9a5f0),
    border: Color::hex(0x3a4056),
    focus: Color::hex(0x7ab8f5),
    selection_bg: Color::hex(0x46507a),
    selection_fg: Color::hex(0xffffff),
    highlight_bg: Color::hex(0x343a50),
    highlight_fg: Color::hex(0xffffff),
    input_bg: Color::hex(0x232735),
    input_focused_bg: Color::hex(0x2c3144),
    cursor: Color::hex(0xb9a5f0),
    track: Color::hex(0x232735),
    thumb: Color::hex(0x4a5270),
    success: Color::hex(0x8fd694),
    warning: Color::hex(0xe8b86b),
    error: Color::hex(0xf08a7e),
};

pub const LIGHT: Theme = Theme {
    background: Color::hex(0xfbfbfe),
    surface: Color::hex(0xeff0f7),
    foreground: Color::hex(0x262b3d),
    muted: Color::hex(0x626b85),
    accent: Color::hex(0x6a4fc4),
    border: Color::hex(0xc9cde0),
    focus: Color::hex(0x1c66b3),
    selection_bg: Color::hex(0xcfd6f5),
    selection_fg: Color::hex(0x262b3d),
    highlight_bg: Color::hex(0xdcdff0),
    highlight_fg: Color::hex(0x12151f),
    input_bg: Color::hex(0xeff0f7),
    input_focused_bg: Color::hex(0xe2e4f2),
    cursor: Color::hex(0x6a4fc4),
    track: Color::hex(0xeff0f7),
    thumb: Color::hex(0xb0b6cf),
    success: Color::hex(0x2a7a35),
    warning: Color::hex(0x94600a),
    error: Color::hex(0xb83a2c),
};

pub fn method_color(theme: &Theme, method: &str) -> Color {
    match method {
        "GET" => theme.focus,
        "POST" => theme.success,
        "PUT" | "PATCH" => theme.warning,
        "DELETE" => theme.error,
        _ => theme.muted,
    }
}

pub fn status_color(theme: &Theme, status: u16) -> Color {
    match status {
        200..=299 => theme.success,
        300..=399 => theme.focus,
        400..=499 => theme.warning,
        _ => theme.error,
    }
}

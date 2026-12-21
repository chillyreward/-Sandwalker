//! Key names for `press`. Returns (key, code, windowsVirtualKeyCode, text).
pub fn lookup(name: &str) -> Option<(String, String, i64, Option<String>)> {
    let named: Option<(&str, &str, i64, Option<&str>)> = match name {
        "Enter" => Some(("Enter", "Enter", 13, Some("\r"))),
        "Tab" => Some(("Tab", "Tab", 9, None)),
        "Backspace" => Some(("Backspace", "Backspace", 8, None)),
        "Delete" => Some(("Delete", "Delete", 46, None)),
        "Escape" => Some(("Escape", "Escape", 27, None)),
        "ArrowLeft" => Some(("ArrowLeft", "ArrowLeft", 37, None)),
        "ArrowUp" => Some(("ArrowUp", "ArrowUp", 38, None)),
        "ArrowRight" => Some(("ArrowRight", "ArrowRight", 39, None)),
        "ArrowDown" => Some(("ArrowDown", "ArrowDown", 40, None)),
        "Space" | " " => Some((" ", "Space", 32, Some(" "))),
        _ => None,
    };
    if let Some((k, c, v, t)) = named { return Some((k.into(), c.into(), v, t.map(String::from))); }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => {
            let up = c.to_ascii_uppercase();
            let code = if c.is_ascii_alphabetic() { format!("Key{up}") } else if c.is_ascii_digit() { format!("Digit{c}") } else { String::new() };
            Some((c.to_string(), code, up as i64, Some(c.to_string())))
        }
        _ => None,
    }
}

use monte_core::Side;

pub(crate) const FIELD_NAME_WIDTH: usize = 24;
const TOTAL_WIDTH: usize = 15;

pub(crate) fn optional_display<T: std::fmt::Display>(value: Option<T>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "-".to_owned())
}

pub(crate) fn optional_quantity(value: Option<f64>) -> String {
    value.map(format_quantity).unwrap_or_else(|| "-".to_owned())
}

pub(crate) fn optional_side(value: Option<Side>) -> String {
    value
        .map(|side| side_label(side).to_owned())
        .unwrap_or_else(|| "-".to_owned())
}

pub(crate) fn format_total(value: f64) -> String {
    let value = display_zero(value);
    format!("{value:>width$.6}", width = TOTAL_WIDTH)
}

pub(crate) fn format_quantity(value: f64) -> String {
    let value = display_zero(value);
    format!("{value:.6}")
}

fn display_zero(value: f64) -> f64 {
    if value.abs() < 0.0000005 { 0.0 } else { value }
}

pub(crate) fn side_label(side: Side) -> &'static str {
    match side {
        Side::Buy => "Buy",
        Side::Sell => "Sell",
    }
}

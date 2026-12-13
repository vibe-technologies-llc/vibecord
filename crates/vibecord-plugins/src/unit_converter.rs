use vibecord_plugin_api::{
    CommandReply, HookContext, MessageCommand, MessageInvocation, Plugin, PluginMeta,
    PluginSettings, SettingKind, SettingSpec,
};

const CONVERT: &str = "Convert Units";
const SYSTEM: &str = "system";
const METRIC: &str = "metric";
const IMPERIAL: &str = "imperial";
const MAX_CONVERSIONS: usize = 25;
const UNAVAILABLE: &str =
    "Discord no longer has this message (it was deleted, or fetching it failed).";

static META: PluginMeta = PluginMeta {
    id: "unit-converter",
    name: "Unit Converter",
    description: "Adds Convert Units to the Apps menu: lengths, weights, temperatures and volumes in your system.",
    authors: &["vibecord"],
    enabled_by_default: true,
    required: false,
    settings: &[SettingSpec {
        key: SYSTEM,
        description: "The system to convert into.",
        kind: SettingKind::Choice {
            default: METRIC,
            options: &[METRIC, IMPERIAL],
        },
    }],
    message_commands: &[MessageCommand {
        name: CONVERT,
        description: "Converts the units in the message into your system.",
        icon: None,
    }],
    chat_commands: &[],
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum System {
    Metric,
    Imperial,
}

impl System {
    fn other(self) -> Self {
        match self {
            Self::Metric => Self::Imperial,
            Self::Imperial => Self::Metric,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Metric => METRIC,
            Self::Imperial => IMPERIAL,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dimension {
    Length,
    Mass,
    Volume,
    Temperature,
}

#[derive(Debug, PartialEq)]
struct Unit {
    symbol: &'static str,
    dimension: Dimension,
    system: System,
    per_base: f64,
}

const fn unit(symbol: &'static str, dimension: Dimension, system: System, per_base: f64) -> Unit {
    Unit {
        symbol,
        dimension,
        system,
        per_base,
    }
}

static MILLIMETRE: Unit = unit("mm", Dimension::Length, System::Metric, 0.001);
static CENTIMETRE: Unit = unit("cm", Dimension::Length, System::Metric, 0.01);
static METRE: Unit = unit("m", Dimension::Length, System::Metric, 1.0);
static KILOMETRE: Unit = unit("km", Dimension::Length, System::Metric, 1000.0);
static INCH: Unit = unit("in", Dimension::Length, System::Imperial, 0.0254);
static FOOT: Unit = unit("ft", Dimension::Length, System::Imperial, 0.3048);
static YARD: Unit = unit("yd", Dimension::Length, System::Imperial, 0.9144);
static MILE: Unit = unit("mi", Dimension::Length, System::Imperial, 1609.344);
static GRAM: Unit = unit("g", Dimension::Mass, System::Metric, 0.001);
static KILOGRAM: Unit = unit("kg", Dimension::Mass, System::Metric, 1.0);
static OUNCE: Unit = unit("oz", Dimension::Mass, System::Imperial, 0.028_349_523_125);
static POUND: Unit = unit("lb", Dimension::Mass, System::Imperial, 0.453_592_37);
static STONE: Unit = unit("st", Dimension::Mass, System::Imperial, 6.350_293_18);
static MILLILITRE: Unit = unit("mL", Dimension::Volume, System::Metric, 0.001);
static LITRE: Unit = unit("L", Dimension::Volume, System::Metric, 1.0);
static FLUID_OUNCE: Unit = unit(
    "fl oz",
    Dimension::Volume,
    System::Imperial,
    0.029_573_529_562_5,
);
static CUP: Unit = unit("cups", Dimension::Volume, System::Imperial, 0.236_588_236_5);
static PINT: Unit = unit("pt", Dimension::Volume, System::Imperial, 0.473_176_473);
static QUART: Unit = unit("qt", Dimension::Volume, System::Imperial, 0.946_352_946);
static GALLON: Unit = unit("gal", Dimension::Volume, System::Imperial, 3.785_411_784);
static CELSIUS: Unit = unit("°C", Dimension::Temperature, System::Metric, 1.0);
static FAHRENHEIT: Unit = unit("°F", Dimension::Temperature, System::Imperial, 1.0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Spacing {
    MaySpace,
    Attached,
}

struct Alias {
    text: &'static str,
    unit: &'static Unit,
    spacing: Spacing,
}

const fn spaced(text: &'static str, unit: &'static Unit) -> Alias {
    Alias {
        text,
        unit,
        spacing: Spacing::MaySpace,
    }
}

const fn attached(text: &'static str, unit: &'static Unit) -> Alias {
    Alias {
        text,
        unit,
        spacing: Spacing::Attached,
    }
}

static ALIASES: &[Alias] = &[
    spaced("mm", &MILLIMETRE),
    spaced("millimeter", &MILLIMETRE),
    spaced("millimeters", &MILLIMETRE),
    spaced("millimetre", &MILLIMETRE),
    spaced("millimetres", &MILLIMETRE),
    spaced("cm", &CENTIMETRE),
    spaced("centimeter", &CENTIMETRE),
    spaced("centimeters", &CENTIMETRE),
    spaced("centimetre", &CENTIMETRE),
    spaced("centimetres", &CENTIMETRE),
    spaced("m", &METRE),
    spaced("meter", &METRE),
    spaced("meters", &METRE),
    spaced("metre", &METRE),
    spaced("metres", &METRE),
    spaced("km", &KILOMETRE),
    spaced("kms", &KILOMETRE),
    spaced("kilometer", &KILOMETRE),
    spaced("kilometers", &KILOMETRE),
    spaced("kilometre", &KILOMETRE),
    spaced("kilometres", &KILOMETRE),
    spaced("in", &INCH),
    spaced("inch", &INCH),
    spaced("inches", &INCH),
    attached("\"", &INCH),
    attached("″", &INCH),
    spaced("ft", &FOOT),
    spaced("foot", &FOOT),
    spaced("feet", &FOOT),
    attached("'", &FOOT),
    attached("′", &FOOT),
    spaced("yd", &YARD),
    spaced("yds", &YARD),
    spaced("yard", &YARD),
    spaced("yards", &YARD),
    spaced("mi", &MILE),
    spaced("mile", &MILE),
    spaced("miles", &MILE),
    spaced("g", &GRAM),
    spaced("gram", &GRAM),
    spaced("grams", &GRAM),
    spaced("gramme", &GRAM),
    spaced("grammes", &GRAM),
    spaced("kg", &KILOGRAM),
    spaced("kgs", &KILOGRAM),
    spaced("kilo", &KILOGRAM),
    spaced("kilos", &KILOGRAM),
    spaced("kilogram", &KILOGRAM),
    spaced("kilograms", &KILOGRAM),
    spaced("oz", &OUNCE),
    spaced("ounce", &OUNCE),
    spaced("ounces", &OUNCE),
    spaced("lb", &POUND),
    spaced("lbs", &POUND),
    spaced("pound", &POUND),
    spaced("pounds", &POUND),
    spaced("stone", &STONE),
    spaced("stones", &STONE),
    spaced("ml", &MILLILITRE),
    spaced("milliliter", &MILLILITRE),
    spaced("milliliters", &MILLILITRE),
    spaced("millilitre", &MILLILITRE),
    spaced("millilitres", &MILLILITRE),
    spaced("l", &LITRE),
    spaced("L", &LITRE),
    spaced("liter", &LITRE),
    spaced("liters", &LITRE),
    spaced("litre", &LITRE),
    spaced("litres", &LITRE),
    spaced("fl oz", &FLUID_OUNCE),
    spaced("fl. oz", &FLUID_OUNCE),
    spaced("floz", &FLUID_OUNCE),
    spaced("fluid ounce", &FLUID_OUNCE),
    spaced("fluid ounces", &FLUID_OUNCE),
    spaced("cup", &CUP),
    spaced("cups", &CUP),
    spaced("pt", &PINT),
    spaced("pint", &PINT),
    spaced("pints", &PINT),
    spaced("qt", &QUART),
    spaced("quart", &QUART),
    spaced("quarts", &QUART),
    spaced("gal", &GALLON),
    spaced("gallon", &GALLON),
    spaced("gallons", &GALLON),
    spaced("°C", &CELSIUS),
    spaced("° C", &CELSIUS),
    spaced("ºC", &CELSIUS),
    spaced("C", &CELSIUS),
    spaced("celsius", &CELSIUS),
    spaced("degrees C", &CELSIUS),
    spaced("degrees celsius", &CELSIUS),
    spaced("°F", &FAHRENHEIT),
    spaced("° F", &FAHRENHEIT),
    spaced("ºF", &FAHRENHEIT),
    spaced("F", &FAHRENHEIT),
    spaced("fahrenheit", &FAHRENHEIT),
    spaced("degrees F", &FAHRENHEIT),
    spaced("degrees fahrenheit", &FAHRENHEIT),
];

#[derive(Debug, PartialEq)]
struct Quantity {
    start: usize,
    end: usize,
    unit: &'static Unit,
    base: f64,
}

fn alias_matches(text: &str, alias: &Alias) -> bool {
    let Some(candidate) = text.get(..alias.text.len()) else {
        return false;
    };

    let single_letter = alias.text.len() == 1 && alias.text.as_bytes()[0].is_ascii_alphabetic();
    let same = if single_letter {
        candidate == alias.text
    } else {
        candidate.eq_ignore_ascii_case(alias.text)
    };

    let next = text[alias.text.len()..].chars().next();
    let bounded = match alias.spacing {
        Spacing::Attached => !next.is_some_and(char::is_alphabetic),
        Spacing::MaySpace => !next.is_some_and(char::is_alphanumeric),
    };

    same && bounded
}

fn unit_at(text: &str, spaced_out: bool) -> Option<&'static Alias> {
    ALIASES
        .iter()
        .filter(|alias| !(spaced_out && alias.spacing == Spacing::Attached))
        .filter(|alias| alias_matches(text, alias))
        .max_by_key(|alias| alias.text.len())
}

fn number_at(text: &str) -> Option<(f64, usize)> {
    let bytes = text.as_bytes();
    let digits = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };

    let mut end = digits(0);

    if end == 0 {
        return None;
    }

    let mut literal: String = text[..end].to_owned();

    while bytes.get(end) == Some(&b',') && digits(end + 1) == 3 {
        literal.push_str(&text[end + 1..end + 4]);
        end += 4;
    }

    if bytes.get(end) == Some(&b'.') && digits(end + 1) > 0 {
        let fraction = digits(end + 1);

        literal.push_str(&text[end..end + 1 + fraction]);
        end += 1 + fraction;
    }

    literal.parse().ok().map(|value| (value, end))
}

fn starts_a_number(text: &str, at: usize) -> bool {
    let before = text[..at].chars().next_back();

    !before.is_some_and(|previous| previous.is_alphanumeric() || ".,:/\\#@<&$%^".contains(previous))
}

fn quantity_at(text: &str, start: usize) -> Option<Quantity> {
    let negative = start > 0
        && text.as_bytes()[start - 1] == b'-'
        && !text[..start - 1]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
    let (value, length) = number_at(&text[start..])?;
    let after_number = start + length;
    let spaced_out = text[after_number..].starts_with(' ');

    let unit_start = after_number + usize::from(spaced_out);
    let alias = unit_at(&text[unit_start..], spaced_out)?;

    let value = if negative { -value } else { value };
    let base = match alias.unit.dimension {
        Dimension::Temperature if alias.unit.system == System::Imperial => {
            (value - 32.0) * 5.0 / 9.0
        }
        _ => value * alias.unit.per_base,
    };

    Some(Quantity {
        start: if negative { start - 1 } else { start },
        end: unit_start + alias.text.len(),
        unit: alias.unit,
        base,
    })
}

fn quantities(text: &str) -> Vec<Quantity> {
    let mut found: Vec<Quantity> = Vec::new();
    let mut at = 0;

    while at < text.len() {
        let is_start = text.as_bytes()[at].is_ascii_digit() && starts_a_number(text, at);

        let Some(quantity) = is_start.then(|| quantity_at(text, at)).flatten() else {
            at += text[at..].chars().next().map_or(1, char::len_utf8);
            continue;
        };

        at = quantity.end;

        match found.last_mut() {
            Some(feet) if feet.unit == &FOOT && quantity.unit == &INCH && feet.base >= 0.0 => {
                let gap = &text[feet.end..quantity.start];

                if gap.is_empty() || gap == " " {
                    feet.end = quantity.end;
                    feet.base += quantity.base;
                    continue;
                }

                found.push(quantity);
            }
            _ => found.push(quantity),
        }
    }

    found
}

fn number(value: f64) -> String {
    let decimals = match value.abs() {
        magnitude if magnitude >= 100.0 => 0,
        magnitude if magnitude >= 10.0 => 1,
        _ => 2,
    };

    let mut text = format!("{value:.decimals$}");

    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_owned();
    }

    if text == "-0" { "0".to_owned() } else { text }
}

fn in_unit(base: f64, unit: &Unit) -> String {
    format!("{} {}", number(base / unit.per_base), unit.symbol)
}

fn feet_and_inches(metres: f64) -> String {
    let total = (metres / INCH.per_base).round();
    let feet = (total / 12.0).floor();

    let inches = total - feet * 12.0;

    if inches == 0.0 {
        format!("{feet} ft")
    } else {
        format!("{feet} ft {inches} in")
    }
}

fn render(base: f64, dimension: Dimension, system: System) -> String {
    let magnitude = base.abs();

    match (dimension, system) {
        (Dimension::Length, System::Metric) => in_unit(
            base,
            match magnitude {
                m if m < 0.01 => &MILLIMETRE,
                m if m < 1.0 => &CENTIMETRE,
                m if m < 1000.0 => &METRE,
                _ => &KILOMETRE,
            },
        ),
        (Dimension::Length, System::Imperial) => match magnitude {
            m if m < FOOT.per_base => in_unit(base, &INCH),
            m if m < 10.0 * FOOT.per_base && base > 0.0 => feet_and_inches(base),
            m if m < 0.1 * MILE.per_base => in_unit(base, &FOOT),
            _ => in_unit(base, &MILE),
        },
        (Dimension::Mass, System::Metric) => {
            in_unit(base, if magnitude < 1.0 { &GRAM } else { &KILOGRAM })
        }
        (Dimension::Mass, System::Imperial) => in_unit(
            base,
            if magnitude < POUND.per_base {
                &OUNCE
            } else {
                &POUND
            },
        ),
        (Dimension::Volume, System::Metric) => {
            in_unit(base, if magnitude < 1.0 { &MILLILITRE } else { &LITRE })
        }
        (Dimension::Volume, System::Imperial) => in_unit(
            base,
            match magnitude {
                m if m < QUART.per_base => &FLUID_OUNCE,
                m if m < GALLON.per_base => &QUART,
                _ => &GALLON,
            },
        ),
        (Dimension::Temperature, System::Metric) => format!("{}°C", number(base)),
        (Dimension::Temperature, System::Imperial) => {
            format!("{}°F", number(base * 9.0 / 5.0 + 32.0))
        }
    }
}

fn convert(text: &str, system: System) -> Vec<String> {
    quantities(text)
        .into_iter()
        .filter(|quantity| quantity.unit.system != system)
        .take(MAX_CONVERSIONS)
        .map(|quantity| {
            format!(
                "`{}` → **{}**",
                &text[quantity.start..quantity.end],
                render(quantity.base, quantity.unit.dimension, system)
            )
        })
        .collect()
}

pub struct UnitConverter {
    system: System,
}

impl Default for UnitConverter {
    fn default() -> Self {
        Self {
            system: System::Metric,
        }
    }
}

impl Plugin for UnitConverter {
    fn meta(&self) -> &'static PluginMeta {
        &META
    }

    fn configure(&mut self, settings: &PluginSettings) {
        self.system = if settings.text(SYSTEM) == IMPERIAL {
            System::Imperial
        } else {
            System::Metric
        };
    }

    fn on_message_command(
        &mut self,
        _context: HookContext<'_>,
        invocation: &MessageInvocation<'_>,
    ) -> CommandReply {
        let Some(message) = invocation.message else {
            return CommandReply::text(UNAVAILABLE);
        };

        let content = message
            .get("content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let lines = convert(content, self.system);

        if lines.is_empty() {
            return CommandReply::text(format!(
                "No {} units to convert in this message.",
                self.system.other().name()
            ));
        }

        CommandReply::text(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use vibecord_plugin_api::{Session, Snowflake};

    use super::*;
    use crate::testing::{configured, context};

    fn to_metric(text: &str) -> Vec<String> {
        convert(text, System::Metric)
    }

    fn to_imperial(text: &str) -> Vec<String> {
        convert(text, System::Imperial)
    }

    #[test]
    fn imperial_lengths_weights_volumes_and_temperatures_become_metric() {
        assert_eq!(
            to_metric("ran 3 miles, lifted 225 lbs, drank 16 fl oz at 72°F"),
            vec![
                "`3 miles` → **4.83 km**",
                "`225 lbs` → **102 kg**",
                "`16 fl oz` → **473 mL**",
                "`72°F` → **22.2°C**",
            ]
        );
        assert_eq!(to_metric("a 6 inch sub"), vec!["`6 inch` → **15.2 cm**"]);
        assert_eq!(to_metric("2 gallons"), vec!["`2 gallons` → **7.57 L**"]);
    }

    #[test]
    fn feet_and_inches_are_read_together() {
        assert_eq!(to_metric("I'm 5'11\" tall"), vec!["`5'11\"` → **1.8 m**"]);
        assert_eq!(to_metric("6 ft 2 in"), vec!["`6 ft 2 in` → **1.88 m**"]);
        assert_eq!(to_imperial("180 cm"), vec!["`180 cm` → **5 ft 11 in**"]);
        assert_eq!(to_imperial("1.83 m"), vec!["`1.83 m` → **6 ft**"]);
    }

    #[test]
    fn metric_becomes_imperial_with_a_unit_that_fits() {
        assert_eq!(
            to_imperial("5 km, 300 g, 2 L, -5 °C and 1,500 m"),
            vec![
                "`5 km` → **3.11 mi**",
                "`300 g` → **10.6 oz**",
                "`2 L` → **2.11 qt**",
                "`-5 °C` → **23°F**",
                "`1,500 m` → **0.93 mi**",
            ]
        );
    }

    #[test]
    fn units_already_in_the_system_and_lookalikes_are_left_alone() {
        assert!(to_metric("5 km and 20°C").is_empty());
        assert!(to_metric("the 90's, 1080p, v2 m, 3 minutes, <t:1765400000:R>").is_empty());
        assert!(to_metric("x5ft and 5ftx").is_empty());
        assert!(to_metric("10 c").is_empty());
    }

    fn invoke(plugin: &mut UnitConverter, message: Option<&Value>) -> String {
        let session = Session::default();

        plugin
            .on_message_command(
                context(&session),
                &MessageInvocation {
                    command: CONVERT,
                    message_id: Snowflake(1),
                    channel_id: Snowflake(2),
                    guild_id: None,
                    message,
                },
            )
            .content
    }

    #[test]
    fn the_command_converts_into_the_chosen_system() {
        let message = json!({ "content": "it's 30 °C and 10 km away" });

        let mut metric = configured(UnitConverter::default(), json!({}));
        let mut imperial = configured(UnitConverter::default(), json!({ "system": "imperial" }));

        assert_eq!(
            invoke(&mut metric, Some(&message)),
            "No imperial units to convert in this message."
        );
        assert_eq!(
            invoke(&mut imperial, Some(&message)),
            "`30 °C` → **86°F**\n`10 km` → **6.21 mi**"
        );
        assert_eq!(invoke(&mut imperial, None), UNAVAILABLE);
    }
}

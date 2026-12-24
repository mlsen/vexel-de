//! The keyboard layouts to choose from.

use vexel_protocol::config::KeyboardConfig;

/// Name, XKB layout and variant. The same list as the installer of VEXEL OS offers
/// (`KB_PRESETS` in vexel-install), so that whatever was picked there is found here.
const PRESETS: &[(&str, &str, &str)] = &[
    ("US AltGr-Intl + DE", "us,de", "altgr-intl,"),
    ("Deutsch + US AltGr-Intl", "de,us", ",altgr-intl"),
    ("Deutsch + US", "de,us", ""),
    ("Deutsch (QWERTZ)", "de", ""),
    ("Deutsch (Österreich)", "at", ""),
    ("Deutsch (Schweiz)", "ch", "de_nodeadkeys"),
    ("English (US)", "us", ""),
    ("English (US AltGr-Intl)", "us", "altgr-intl"),
    ("English (UK)", "gb", ""),
    ("Français (AZERTY)", "fr", ""),
    ("Español", "es", ""),
    ("Italiano", "it", ""),
    ("Nederlands", "nl", ""),
    ("Polski", "pl", ""),
    ("US Colemak", "us", "colemak"),
    ("US Dvorak", "us", "dvorak"),
];

/// An XKB layout list with the variants belonging to it, as in `vexel.kdl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbLayout {
    pub layout: String,
    pub variant: String,
}

impl KbLayout {
    pub fn of(config: &KeyboardConfig) -> Self {
        Self {
            layout: config.layout.clone(),
            variant: config.variant.clone(),
        }
    }

    /// `us(altgr-intl)`
    pub fn code(&self) -> String {
        if self.variant.is_empty() {
            self.layout.clone()
        } else {
            format!("{}({})", self.layout, self.variant)
        }
    }

    pub fn label(&self) -> String {
        presets()
            .find(|(_, preset)| preset.same_as(self))
            .map_or_else(|| self.code(), |(label, _)| label.to_string())
    }

    /// `de` with the variant list `,` means the same as `de` without one.
    pub fn same_as(&self, other: &Self) -> bool {
        self.layout == other.layout
            && self.variant.trim_end_matches(',') == other.variant.trim_end_matches(',')
    }
}

fn presets() -> impl Iterator<Item = (&'static str, KbLayout)> {
    PRESETS.iter().map(|&(label, layout, variant)| {
        let layout = KbLayout {
            layout: layout.into(),
            variant: variant.into(),
        };
        (label, layout)
    })
}

/// What the list shows: the presets, preceded by the layouts in `others` and the current one
/// if they are something else.
pub fn choices(current: &KbLayout, others: &[KbLayout]) -> Vec<KbLayout> {
    let mut all = others.to_vec();
    remember(&mut all, current.clone());
    all.extend(presets().map(|(_, preset)| preset));
    all
}

/// Adds `layout` to `others` unless it is a preset or already there.
pub fn remember(others: &mut Vec<KbLayout>, layout: KbLayout) {
    let known = presets().any(|(_, preset)| preset.same_as(&layout))
        || others.iter().any(|other| other.same_as(&layout));
    if !known {
        others.push(layout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(layout: &str, variant: &str) -> KbLayout {
        KbLayout {
            layout: layout.into(),
            variant: variant.into(),
        }
    }

    #[test]
    fn a_layout_of_ones_own_stays_on_offer_after_trying_another() {
        let mut others = Vec::new();
        let own = layout("se", "nodeadkeys");
        assert!(choices(&own, &others).contains(&own));
        remember(&mut others, own.clone());
        let next = layout("at", "");
        let list = choices(&next, &others);
        assert!(list.contains(&own));
        // Presets are not listed twice.
        assert_eq!(list.iter().filter(|l| l.same_as(&next)).count(), 1);
        remember(&mut others, next);
        assert_eq!(others, [own]);
    }

    #[test]
    fn the_default_layout_is_in_the_list() {
        let default = KbLayout::of(&KeyboardConfig::default());
        assert_eq!(choices(&default, &[]).len(), PRESETS.len());
        assert_eq!(layout("de", ",").label(), "Deutsch (QWERTZ)");
    }
}

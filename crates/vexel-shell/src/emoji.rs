#[derive(Debug, Clone, Copy)]
pub struct EmojiEntry {
    pub glyph: &'static str,
    /// English (CLDR-style) name.
    pub name: &'static str,
    /// German name, shown when the UI language is German.
    pub name_de: &'static str,
    /// Extra English & German search terms (matched, never displayed).
    pub keywords: &'static str,
}

impl EmojiEntry {
    /// The emoji's name in the given UI language code (`"de"`, `"en"`, ...).
    pub fn display_name(&self, locale: &str) -> &'static str {
        if locale == "de" || locale.starts_with("de-") || locale.starts_with("de_") {
            self.name_de
        } else {
            self.name
        }
    }
}

/// Curated daily-driver emoji catalog with English & German search keywords.
pub const EMOJIS: &[EmojiEntry] = &[
    // Smileys & reactions
    EmojiEntry {
        glyph: "😀",
        name: "Grinning Face",
        name_de: "Grinsendes Gesicht",
        keywords: "smile happy grin lachen grinsen froh",
    },
    EmojiEntry {
        glyph: "😄",
        name: "Beaming Smile",
        name_de: "Strahlendes Lächeln",
        keywords: "happy laugh smile lachen freude",
    },
    EmojiEntry {
        glyph: "😁",
        name: "Beaming Eyes",
        name_de: "Strahlende Augen",
        keywords: "grin teeth happy grinsen",
    },
    EmojiEntry {
        glyph: "😂",
        name: "Face with Tears of Joy",
        name_de: "Freudentränen",
        keywords: "lol laugh cry funny lachen traenen lustig",
    },
    EmojiEntry {
        glyph: "🤣",
        name: "Rolling on the Floor Laughing",
        name_de: "Vor Lachen am Boden",
        keywords: "rofl lol lmao lachen",
    },
    EmojiEntry {
        glyph: "😊",
        name: "Smiling Face",
        name_de: "Lächelndes Gesicht",
        keywords: "blush warm happy danke laecheln lieb",
    },
    EmojiEntry {
        glyph: "😉",
        name: "Winking Face",
        name_de: "Zwinkerndes Gesicht",
        keywords: "wink zwinkern flirty",
    },
    EmojiEntry {
        glyph: "😍",
        name: "Heart Eyes",
        name_de: "Herzaugen",
        keywords: "love adore verliebt herzen toll",
    },
    EmojiEntry {
        glyph: "🥰",
        name: "Smiling with Hearts",
        name_de: "Lächeln mit Herzen",
        keywords: "love cute adore verliebt herzen",
    },
    EmojiEntry {
        glyph: "😘",
        name: "Blowing a Kiss",
        name_de: "Kusshand",
        keywords: "kiss kuss liebe",
    },
    EmojiEntry {
        glyph: "😎",
        name: "Smiling with Sunglasses",
        name_de: "Lächeln mit Sonnenbrille",
        keywords: "cool sunglasses sonnenbrille laessig",
    },
    EmojiEntry {
        glyph: "🤩",
        name: "Star-Struck",
        name_de: "Sternenaugen",
        keywords: "wow star amazed begeistert sterne",
    },
    EmojiEntry {
        glyph: "🥳",
        name: "Partying Face",
        name_de: "Partygesicht",
        keywords: "party celebrate birthday feiern geburtstag",
    },
    EmojiEntry {
        glyph: "🤔",
        name: "Thinking Face",
        name_de: "Nachdenkliches Gesicht",
        keywords: "think hmm wonder nachdenken ueberlegen",
    },
    EmojiEntry {
        glyph: "🤨",
        name: "Raised Eyebrow",
        name_de: "Hochgezogene Augenbraue",
        keywords: "skeptical sus zweifel skeptisch",
    },
    EmojiEntry {
        glyph: "😐",
        name: "Neutral Face",
        name_de: "Neutrales Gesicht",
        keywords: "meh poker neutral egal",
    },
    EmojiEntry {
        glyph: "🙄",
        name: "Eye Roll",
        name_de: "Augenrollen",
        keywords: "eyeroll annoyed augenrollen genervt",
    },
    EmojiEntry {
        glyph: "😏",
        name: "Smirking Face",
        name_de: "Süffisantes Grinsen",
        keywords: "smirk smug grinsen",
    },
    EmojiEntry {
        glyph: "😅",
        name: "Grinning Sweat",
        name_de: "Grinsen mit Schweißtropfen",
        keywords: "phew relief nervous schweiss knapp",
    },
    EmojiEntry {
        glyph: "😬",
        name: "Grimacing Face",
        name_de: "Grimasse",
        keywords: "awkward yikes uff peinlich",
    },
    EmojiEntry {
        glyph: "😮",
        name: "Open Mouth",
        name_de: "Offener Mund",
        keywords: "surprised wow oh erstaunt",
    },
    EmojiEntry {
        glyph: "🤯",
        name: "Exploding Head",
        name_de: "Explodierender Kopf",
        keywords: "mindblown boom wow krass kopf",
    },
    EmojiEntry {
        glyph: "😱",
        name: "Screaming in Fear",
        name_de: "Schreien vor Angst",
        keywords: "shock panic omg schock angst",
    },
    EmojiEntry {
        glyph: "😢",
        name: "Crying Face",
        name_de: "Weinendes Gesicht",
        keywords: "sad tear cry traurig weinen",
    },
    EmojiEntry {
        glyph: "😭",
        name: "Loudly Crying",
        name_de: "Heulendes Gesicht",
        keywords: "sob cry sad heulen weinen",
    },
    EmojiEntry {
        glyph: "😤",
        name: "Huffing with Anger",
        name_de: "Schnaubend vor Wut",
        keywords: "angry triumph wuetend schnauben",
    },
    EmojiEntry {
        glyph: "😡",
        name: "Pouting Face",
        name_de: "Wütendes Gesicht",
        keywords: "mad rage angry sauer wut",
    },
    EmojiEntry {
        glyph: "🤬",
        name: "Cursing Face",
        name_de: "Fluchendes Gesicht",
        keywords: "swear angry fluchen wut",
    },
    EmojiEntry {
        glyph: "😴",
        name: "Sleeping Face",
        name_de: "Schlafendes Gesicht",
        keywords: "sleep tired zzz schlafen muede",
    },
    EmojiEntry {
        glyph: "🥱",
        name: "Yawning Face",
        name_de: "Gähnendes Gesicht",
        keywords: "yawn tired bored gaehnen muede",
    },
    EmojiEntry {
        glyph: "🤒",
        name: "Face with Thermometer",
        name_de: "Gesicht mit Fieberthermometer",
        keywords: "sick ill fever krank fieber",
    },
    EmojiEntry {
        glyph: "🤢",
        name: "Nauseated Face",
        name_de: "Übelkeit",
        keywords: "sick gross uebelkeit ekel",
    },
    EmojiEntry {
        glyph: "😇",
        name: "Smiling with Halo",
        name_de: "Lächeln mit Heiligenschein",
        keywords: "angel innocent engel unschuldig",
    },
    EmojiEntry {
        glyph: "🤓",
        name: "Nerd Face",
        name_de: "Nerd-Gesicht",
        keywords: "nerd geek glasses brille schlau",
    },
    EmojiEntry {
        glyph: "🧐",
        name: "Face with Monocle",
        name_de: "Gesicht mit Monokel",
        keywords: "inspect classy monokel pruefen",
    },
    EmojiEntry {
        glyph: "🫡",
        name: "Saluting Face",
        name_de: "Salutierendes Gesicht",
        keywords: "salute aye sir salutieren respekt",
    },
    EmojiEntry {
        glyph: "🫠",
        name: "Melting Face",
        name_de: "Schmelzendes Gesicht",
        keywords: "melt hot awkward schmelzen",
    },
    EmojiEntry {
        glyph: "🤗",
        name: "Hugging Face",
        name_de: "Umarmendes Gesicht",
        keywords: "hug umarmen knuddeln",
    },
    EmojiEntry {
        glyph: "🤭",
        name: "Hand Over Mouth",
        name_de: "Hand vor dem Mund",
        keywords: "oops giggle ups kichern",
    },
    EmojiEntry {
        glyph: "🤫",
        name: "Shushing Face",
        name_de: "Psst-Gesicht",
        keywords: "quiet secret psst leise geheim",
    },
    EmojiEntry {
        glyph: "🤡",
        name: "Clown Face",
        name_de: "Clownsgesicht",
        keywords: "clown joke witz",
    },
    EmojiEntry {
        glyph: "💀",
        name: "Skull",
        name_de: "Totenkopf",
        keywords: "dead rip totenkopf tot",
    },
    EmojiEntry {
        glyph: "👻",
        name: "Ghost",
        name_de: "Gespenst",
        keywords: "ghost boo geist halloween",
    },
    EmojiEntry {
        glyph: "🤖",
        name: "Robot",
        name_de: "Roboter",
        keywords: "bot ai roboter ki",
    },
    EmojiEntry {
        glyph: "👽",
        name: "Alien",
        name_de: "Außerirdischer",
        keywords: "ufo space alien ausserirdisch",
    },
    // Gestures & hands
    EmojiEntry {
        glyph: "👍",
        name: "Thumbs Up",
        name_de: "Daumen hoch",
        keywords: "ok yes good like daumen hoch gut super",
    },
    EmojiEntry {
        glyph: "👎",
        name: "Thumbs Down",
        name_de: "Daumen runter",
        keywords: "no bad dislike daumen runter schlecht",
    },
    EmojiEntry {
        glyph: "👏",
        name: "Clapping Hands",
        name_de: "Klatschende Hände",
        keywords: "clap bravo applause klatschen applaus",
    },
    EmojiEntry {
        glyph: "🙌",
        name: "Raising Hands",
        name_de: "Erhobene Hände",
        keywords: "yay hooray praise jubeln hurra",
    },
    EmojiEntry {
        glyph: "🙏",
        name: "Folded Hands",
        name_de: "Gefaltete Hände",
        keywords: "please thanks pray bitte danke",
    },
    EmojiEntry {
        glyph: "🤝",
        name: "Handshake",
        name_de: "Handschlag",
        keywords: "deal agree handschlag abgemacht",
    },
    EmojiEntry {
        glyph: "👋",
        name: "Waving Hand",
        name_de: "Winkende Hand",
        keywords: "hi hello bye moin hallo tschuess winken",
    },
    EmojiEntry {
        glyph: "✌️",
        name: "Victory Hand",
        name_de: "Victory-Zeichen",
        keywords: "peace victory frieden sieg",
    },
    EmojiEntry {
        glyph: "🤞",
        name: "Crossed Fingers",
        name_de: "Gekreuzte Finger",
        keywords: "luck hope daumen druecken glueck",
    },
    EmojiEntry {
        glyph: "👌",
        name: "OK Hand",
        name_de: "OK-Zeichen",
        keywords: "ok perfect genau perfekt",
    },
    EmojiEntry {
        glyph: "💪",
        name: "Flexed Biceps",
        name_de: "Angespannter Bizeps",
        keywords: "strong muscle power stark kraft",
    },
    EmojiEntry {
        glyph: "👀",
        name: "Eyes",
        name_de: "Augen",
        keywords: "look watch see augen schauen gucken",
    },
    EmojiEntry {
        glyph: "🤷",
        name: "Shrug",
        name_de: "Schulterzucken",
        keywords: "shrug idk achselzucken keine ahnung",
    },
    EmojiEntry {
        glyph: "🤦",
        name: "Facepalm",
        name_de: "Facepalm",
        keywords: "facepalm doh kopf fassen",
    },
    // Hearts & symbols
    EmojiEntry {
        glyph: "❤️",
        name: "Red Heart",
        name_de: "Rotes Herz",
        keywords: "love heart herz liebe",
    },
    EmojiEntry {
        glyph: "💜",
        name: "Purple Heart",
        name_de: "Lila Herz",
        keywords: "catppuccin mauve purple heart lila herz",
    },
    EmojiEntry {
        glyph: "💙",
        name: "Blue Heart",
        name_de: "Blaues Herz",
        keywords: "blue heart blaues herz",
    },
    EmojiEntry {
        glyph: "💚",
        name: "Green Heart",
        name_de: "Grünes Herz",
        keywords: "green heart gruenes herz",
    },
    EmojiEntry {
        glyph: "💛",
        name: "Yellow Heart",
        name_de: "Gelbes Herz",
        keywords: "yellow heart gelbes herz",
    },
    EmojiEntry {
        glyph: "🧡",
        name: "Orange Heart",
        name_de: "Oranges Herz",
        keywords: "orange heart oranges herz",
    },
    EmojiEntry {
        glyph: "🖤",
        name: "Black Heart",
        name_de: "Schwarzes Herz",
        keywords: "black dark heart schwarzes herz",
    },
    EmojiEntry {
        glyph: "💔",
        name: "Broken Heart",
        name_de: "Gebrochenes Herz",
        keywords: "sad heartbreak gebrochenes herz",
    },
    EmojiEntry {
        glyph: "✨",
        name: "Sparkles",
        name_de: "Funkeln",
        keywords: "magic shiny new clean glitzer funkeln",
    },
    EmojiEntry {
        glyph: "🔥",
        name: "Fire",
        name_de: "Feuer",
        keywords: "hot lit flame feuer heiss krass",
    },
    EmojiEntry {
        glyph: "💯",
        name: "Hundred Points",
        name_de: "Hundert Punkte",
        keywords: "100 perfect hundert perfekt",
    },
    EmojiEntry {
        glyph: "🎉",
        name: "Party Popper",
        name_de: "Konfettibombe",
        keywords: "tada celebrate launch feiern konfetti",
    },
    EmojiEntry {
        glyph: "🚀",
        name: "Rocket",
        name_de: "Rakete",
        keywords: "ship launch fast deploy rakete schnell",
    },
    EmojiEntry {
        glyph: "⚡",
        name: "High Voltage",
        name_de: "Hochspannung",
        keywords: "fast zap lightning blitz schnell strom",
    },
    EmojiEntry {
        glyph: "💡",
        name: "Light Bulb",
        name_de: "Glühbirne",
        keywords: "idea tip gluehbirne idee tipp",
    },
    EmojiEntry {
        glyph: "⭐",
        name: "Star",
        name_de: "Stern",
        keywords: "star favorite stern favorit",
    },
    EmojiEntry {
        glyph: "🌟",
        name: "Glowing Star",
        name_de: "Leuchtender Stern",
        keywords: "glow star leuchtender stern",
    },
    // Status, dev & productivity
    EmojiEntry {
        glyph: "✅",
        name: "Check Mark Button",
        name_de: "Häkchen",
        keywords: "done yes pass ok haken fertig erledigt",
    },
    EmojiEntry {
        glyph: "❌",
        name: "Cross Mark",
        name_de: "Kreuz",
        keywords: "no fail error wrong kreuz fehler falsch",
    },
    EmojiEntry {
        glyph: "⚠️",
        name: "Warning",
        name_de: "Warnung",
        keywords: "warn alert caution warnung achtung",
    },
    EmojiEntry {
        glyph: "ℹ️",
        name: "Information",
        name_de: "Information",
        keywords: "info help hinweis",
    },
    EmojiEntry {
        glyph: "❓",
        name: "Question Mark",
        name_de: "Fragezeichen",
        keywords: "question what fragezeichen frage",
    },
    EmojiEntry {
        glyph: "❗",
        name: "Exclamation Mark",
        name_de: "Ausrufezeichen",
        keywords: "important alert ausrufezeichen wichtig",
    },
    EmojiEntry {
        glyph: "🐛",
        name: "Bug",
        name_de: "Käfer",
        keywords: "bug issue defect kaefer fehler",
    },
    EmojiEntry {
        glyph: "🔧",
        name: "Wrench",
        name_de: "Schraubenschlüssel",
        keywords: "fix config tool schraubenschluessel reparieren",
    },
    EmojiEntry {
        glyph: "🛠️",
        name: "Hammer and Wrench",
        name_de: "Hammer und Schraubenschlüssel",
        keywords: "build tools dev werkzeug bauen",
    },
    EmojiEntry {
        glyph: "⚙️",
        name: "Gear",
        name_de: "Zahnrad",
        keywords: "settings config zahnrad einstellungen",
    },
    EmojiEntry {
        glyph: "💻",
        name: "Laptop",
        name_de: "Laptop",
        keywords: "code computer dev laptop programmieren",
    },
    EmojiEntry {
        glyph: "🖥️",
        name: "Desktop Computer",
        name_de: "Desktop-Computer",
        keywords: "monitor screen pc bildschirm",
    },
    EmojiEntry {
        glyph: "⌨️",
        name: "Keyboard",
        name_de: "Tastatur",
        keywords: "type keys tastatur tippen",
    },
    EmojiEntry {
        glyph: "🖱️",
        name: "Computer Mouse",
        name_de: "Computermaus",
        keywords: "mouse click maus",
    },
    EmojiEntry {
        glyph: "🔒",
        name: "Locked",
        name_de: "Schloss zu",
        keywords: "lock security ssh private schloss sicher",
    },
    EmojiEntry {
        glyph: "🔓",
        name: "Unlocked",
        name_de: "Schloss offen",
        keywords: "unlock open offen",
    },
    EmojiEntry {
        glyph: "🔑",
        name: "Key",
        name_de: "Schlüssel",
        keywords: "key ssh auth password schluessel",
    },
    EmojiEntry {
        glyph: "📦",
        name: "Package",
        name_de: "Paket",
        keywords: "box release nix crate paket",
    },
    EmojiEntry {
        glyph: "📁",
        name: "File Folder",
        name_de: "Ordner",
        keywords: "folder dir ordner verzeichnis",
    },
    EmojiEntry {
        glyph: "📄",
        name: "Page Facing Up",
        name_de: "Dokument",
        keywords: "file doc document datei dokument",
    },
    EmojiEntry {
        glyph: "📝",
        name: "Memo",
        name_de: "Notiz",
        keywords: "note write edit notiz schreiben",
    },
    EmojiEntry {
        glyph: "📌",
        name: "Pushpin",
        name_de: "Reißzwecke",
        keywords: "pin important anpinnen merken",
    },
    EmojiEntry {
        glyph: "🔍",
        name: "Magnifying Glass",
        name_de: "Lupe",
        keywords: "search find lupe suchen finden",
    },
    EmojiEntry {
        glyph: "🔗",
        name: "Link",
        name_de: "Link",
        keywords: "url chain link verknuepfung",
    },
    EmojiEntry {
        glyph: "📊",
        name: "Bar Chart",
        name_de: "Balkendiagramm",
        keywords: "stats graph metrics diagramm statistik",
    },
    EmojiEntry {
        glyph: "🧪",
        name: "Test Tube",
        name_de: "Reagenzglas",
        keywords: "test lab experiment reagenzglas",
    },
    EmojiEntry {
        glyph: "🧹",
        name: "Broom",
        name_de: "Besen",
        keywords: "clean refactor besen aufraeumen",
    },
    EmojiEntry {
        glyph: "🗑️",
        name: "Wastebasket",
        name_de: "Papierkorb",
        keywords: "trash delete papierkorb loeschen",
    },
    EmojiEntry {
        glyph: "⏱️",
        name: "Stopwatch",
        name_de: "Stoppuhr",
        keywords: "timer fast perf stoppuhr zeit",
    },
    EmojiEntry {
        glyph: "📅",
        name: "Calendar",
        name_de: "Kalender",
        keywords: "date schedule kalender termin",
    },
    EmojiEntry {
        glyph: "🔔",
        name: "Bell",
        name_de: "Glocke",
        keywords: "notify alert glocke benachrichtigung",
    },
    EmojiEntry {
        glyph: "🔇",
        name: "Muted Speaker",
        name_de: "Lautsprecher aus",
        keywords: "mute silent stumm leise",
    },
    EmojiEntry {
        glyph: "🔊",
        name: "Loud Speaker",
        name_de: "Lautsprecher laut",
        keywords: "volume audio sound lautstaerke ton",
    },
    EmojiEntry {
        glyph: "🎵",
        name: "Musical Note",
        name_de: "Musiknote",
        keywords: "music song audio musik lied",
    },
    EmojiEntry {
        glyph: "🎧",
        name: "Headphone",
        name_de: "Kopfhörer",
        keywords: "audio music kopfhoerer",
    },
    EmojiEntry {
        glyph: "📷",
        name: "Camera",
        name_de: "Kamera",
        keywords: "photo screenshot kamera foto",
    },
    // Nature, weather & food
    EmojiEntry {
        glyph: "☀️",
        name: "Sun",
        name_de: "Sonne",
        keywords: "sun light day bright sonne hell tag",
    },
    EmojiEntry {
        glyph: "🌙",
        name: "Crescent Moon",
        name_de: "Mondsichel",
        keywords: "moon night dark mond nacht dunkel",
    },
    EmojiEntry {
        glyph: "❄️",
        name: "Snowflake",
        name_de: "Schneeflocke",
        keywords: "nix snow cold ice schneeflocke kalt",
    },
    EmojiEntry {
        glyph: "🌈",
        name: "Rainbow",
        name_de: "Regenbogen",
        keywords: "rainbow color regenbogen bunt",
    },
    EmojiEntry {
        glyph: "🌧️",
        name: "Cloud with Rain",
        name_de: "Regenwolke",
        keywords: "rain weather regen wetter",
    },
    EmojiEntry {
        glyph: "🌱",
        name: "Seedling",
        name_de: "Keimling",
        keywords: "grow plant fresh pflanze wachsen",
    },
    EmojiEntry {
        glyph: "🌲",
        name: "Evergreen Tree",
        name_de: "Nadelbaum",
        keywords: "tree forest baum wald",
    },
    EmojiEntry {
        glyph: "🐱",
        name: "Cat Face",
        name_de: "Katzengesicht",
        keywords: "cat kitty catppuccin katze",
    },
    EmojiEntry {
        glyph: "🐶",
        name: "Dog Face",
        name_de: "Hundegesicht",
        keywords: "dog puppy hund",
    },
    EmojiEntry {
        glyph: "🦀",
        name: "Crab",
        name_de: "Krebs",
        keywords: "rust ferris crab krabbe",
    },
    EmojiEntry {
        glyph: "🐧",
        name: "Penguin",
        name_de: "Pinguin",
        keywords: "linux tux penguin pinguin",
    },
    EmojiEntry {
        glyph: "☕",
        name: "Hot Beverage",
        name_de: "Heißgetränk",
        keywords: "coffee tea mocha latte kaffee tee",
    },
    EmojiEntry {
        glyph: "🍵",
        name: "Teacup",
        name_de: "Teetasse",
        keywords: "tea matcha tee",
    },
    EmojiEntry {
        glyph: "🍺",
        name: "Beer Mug",
        name_de: "Bierkrug",
        keywords: "beer prost bier",
    },
    EmojiEntry {
        glyph: "🍕",
        name: "Pizza",
        name_de: "Pizza",
        keywords: "pizza food essen",
    },
    EmojiEntry {
        glyph: "🍔",
        name: "Hamburger",
        name_de: "Hamburger",
        keywords: "burger food essen",
    },
    EmojiEntry {
        glyph: "🍰",
        name: "Shortcake",
        name_de: "Kuchenstück",
        keywords: "cake birthday kuchen torte",
    },
    // Arrows & misc
    EmojiEntry {
        glyph: "➡️",
        name: "Right Arrow",
        name_de: "Pfeil nach rechts",
        keywords: "arrow right next pfeil rechts",
    },
    EmojiEntry {
        glyph: "⬅️",
        name: "Left Arrow",
        name_de: "Pfeil nach links",
        keywords: "arrow left back pfeil links",
    },
    EmojiEntry {
        glyph: "⬆️",
        name: "Up Arrow",
        name_de: "Pfeil nach oben",
        keywords: "arrow up pfeil hoch",
    },
    EmojiEntry {
        glyph: "⬇️",
        name: "Down Arrow",
        name_de: "Pfeil nach unten",
        keywords: "arrow down pfeil runter",
    },
    EmojiEntry {
        glyph: "🔄",
        name: "Counterclockwise Arrows",
        name_de: "Pfeile gegen den Uhrzeigersinn",
        keywords: "reload refresh sync neu laden",
    },
    EmojiEntry {
        glyph: "🇩🇪",
        name: "Flag: Germany",
        name_de: "Flagge: Deutschland",
        keywords: "de germany deutschland flagge",
    },
    EmojiEntry {
        glyph: "🇪🇺",
        name: "Flag: European Union",
        name_de: "Flagge: Europäische Union",
        keywords: "eu europe europa flagge",
    },
    EmojiEntry {
        glyph: "🇺🇸",
        name: "Flag: United States",
        name_de: "Flagge: Vereinigte Staaten",
        keywords: "us usa english flagge",
    },
];

/// Lower case with umlauts spelled out, so that "Müde" and "muede" are the same.
fn search_form(text: &str) -> String {
    text.to_lowercase()
        .replace('ä', "ae")
        .replace('ö', "oe")
        .replace('ü', "ue")
        .replace('ß', "ss")
}

/// Searches the emoji catalog by English/German name, English/German keywords, or exact
/// glyph match.
pub fn search_emojis(query: &str) -> Vec<&'static EmojiEntry> {
    let q = search_form(query.trim());
    if q.is_empty() {
        return EMOJIS.iter().collect();
    }
    let terms: Vec<&str> = q.split_whitespace().collect();
    let mut scored: Vec<(i32, &'static EmojiEntry)> = Vec::new();
    for entry in EMOJIS {
        if entry.glyph == query.trim() {
            scored.push((1000, entry));
            continue;
        }
        let name_l = search_form(entry.name);
        let name_de_l = search_form(entry.name_de);
        let kw_l = search_form(entry.keywords);
        let mut total = 0i32;
        let mut matched_all = true;
        for term in &terms {
            if name_l == *term || name_de_l == *term {
                total += 400;
            } else if name_l.starts_with(term) || name_de_l.starts_with(term) {
                total += 260;
            } else if kw_l.split_whitespace().any(|w| w == *term) {
                total += 220;
            } else if kw_l.split_whitespace().any(|w| w.starts_with(term)) {
                total += 150;
            } else if name_l.contains(term) || name_de_l.contains(term) || kw_l.contains(term) {
                total += 80;
            } else {
                matched_all = false;
                break;
            }
        }
        if matched_all && total > 0 {
            scored.push((total, entry));
        }
    }
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().map(|(_, e)| e).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_emojis_in_english_and_german() {
        let rockets = search_emojis("rakete");
        assert_eq!(rockets.first().map(|e| e.glyph), Some("🚀"));

        let rust = search_emojis("rust");
        assert_eq!(rust.first().map(|e| e.glyph), Some("🦀"));

        let all = search_emojis("");
        assert!(all.len() > 100);

        // German names are searchable too ("Glühbirne"), keywords still match.
        let bulb = search_emojis("glühbirne");
        assert_eq!(bulb.first().map(|e| e.glyph), Some("💡"));
        // With or without umlauts, whichever way the catalog spells it.
        let glyphs = |q| {
            let found = search_emojis(q);
            found.iter().map(|e| e.glyph).collect::<Vec<_>>()
        };
        assert!(!glyphs("müde").is_empty());
        assert_eq!(glyphs("müde"), glyphs("muede"));
        assert_eq!(glyphs("MÜDE"), glyphs("muede"));
        assert_eq!(glyphs("gluehbirne"), glyphs("glühbirne"));
        let idea = search_emojis("idee");
        assert!(idea.iter().any(|e| e.glyph == "💡"));
    }

    #[test]
    fn display_name_follows_ui_language_and_is_never_a_keyword_dump() {
        for e in EMOJIS {
            assert!(!e.name.is_empty() && !e.name_de.is_empty(), "{}", e.glyph);
            assert_ne!(e.display_name("de"), e.keywords);
            assert_ne!(e.display_name("en"), e.keywords);
        }
        let rocket = EMOJIS.iter().find(|e| e.glyph == "🚀").unwrap();
        assert_eq!(rocket.display_name("de"), "Rakete");
        assert_eq!(rocket.display_name("de-AT"), "Rakete");
        assert_eq!(rocket.display_name("en"), "Rocket");
        assert_eq!(rocket.display_name("fr"), "Rocket");
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EmojiEntry {
    pub glyph: &'static str,
    pub name: &'static str,
    pub keywords: &'static str,
}

/// Curated daily-driver emoji catalog with English & German search keywords.
pub const EMOJIS: &[EmojiEntry] = &[
    // Smileys & reactions
    EmojiEntry {
        glyph: "😀",
        name: "Grinning Face",
        keywords: "smile happy grin lachen grinsen froh",
    },
    EmojiEntry {
        glyph: "😄",
        name: "Beaming Smile",
        keywords: "happy laugh smile lachen freude",
    },
    EmojiEntry {
        glyph: "😁",
        name: "Beaming Eyes",
        keywords: "grin teeth happy grinsen",
    },
    EmojiEntry {
        glyph: "😂",
        name: "Face with Tears of Joy",
        keywords: "lol laugh cry funny lachen traenen lustig",
    },
    EmojiEntry {
        glyph: "🤣",
        name: "Rolling on the Floor Laughing",
        keywords: "rofl lol lmao lachen",
    },
    EmojiEntry {
        glyph: "😊",
        name: "Smiling Face",
        keywords: "blush warm happy danke laecheln lieb",
    },
    EmojiEntry {
        glyph: "😉",
        name: "Winking Face",
        keywords: "wink zwinkern flirty",
    },
    EmojiEntry {
        glyph: "😍",
        name: "Heart Eyes",
        keywords: "love adore verliebt herzen toll",
    },
    EmojiEntry {
        glyph: "🥰",
        name: "Smiling with Hearts",
        keywords: "love cute adore verliebt herzen",
    },
    EmojiEntry {
        glyph: "😘",
        name: "Blowing a Kiss",
        keywords: "kiss kuss liebe",
    },
    EmojiEntry {
        glyph: "😎",
        name: "Smiling with Sunglasses",
        keywords: "cool sunglasses sonnenbrille laessig",
    },
    EmojiEntry {
        glyph: "🤩",
        name: "Star-Struck",
        keywords: "wow star amazed begeistert sterne",
    },
    EmojiEntry {
        glyph: "🥳",
        name: "Partying Face",
        keywords: "party celebrate birthday feiern geburtstag",
    },
    EmojiEntry {
        glyph: "🤔",
        name: "Thinking Face",
        keywords: "think hmm wonder nachdenken ueberlegen",
    },
    EmojiEntry {
        glyph: "🤨",
        name: "Raised Eyebrow",
        keywords: "skeptical sus zweifel skeptisch",
    },
    EmojiEntry {
        glyph: "😐",
        name: "Neutral Face",
        keywords: "meh poker neutral egal",
    },
    EmojiEntry {
        glyph: "🙄",
        name: "Eye Roll",
        keywords: "eyeroll annoyed augenrollen genervt",
    },
    EmojiEntry {
        glyph: "😏",
        name: "Smirking Face",
        keywords: "smirk smug grinsen",
    },
    EmojiEntry {
        glyph: "😅",
        name: "Grinning Sweat",
        keywords: "phew relief nervous schweiss knapp",
    },
    EmojiEntry {
        glyph: "😬",
        name: "Grimacing Face",
        keywords: "awkward yikes uff peinlich",
    },
    EmojiEntry {
        glyph: "😮",
        name: "Open Mouth",
        keywords: "surprised wow oh erstaunt",
    },
    EmojiEntry {
        glyph: "🤯",
        name: "Exploding Head",
        keywords: "mindblown boom wow krass kopf",
    },
    EmojiEntry {
        glyph: "😱",
        name: "Screaming in Fear",
        keywords: "shock panic omg schock angst",
    },
    EmojiEntry {
        glyph: "😢",
        name: "Crying Face",
        keywords: "sad tear cry traurig weinen",
    },
    EmojiEntry {
        glyph: "😭",
        name: "Loudly Crying",
        keywords: "sob cry sad heulen weinen",
    },
    EmojiEntry {
        glyph: "😤",
        name: "Huffing with Anger",
        keywords: "angry triumph wuetend schnauben",
    },
    EmojiEntry {
        glyph: "😡",
        name: "Pouting Face",
        keywords: "mad rage angry sauer wut",
    },
    EmojiEntry {
        glyph: "🤬",
        name: "Cursing Face",
        keywords: "swear angry fluchen wut",
    },
    EmojiEntry {
        glyph: "😴",
        name: "Sleeping Face",
        keywords: "sleep tired zzz schlafen muede",
    },
    EmojiEntry {
        glyph: "🥱",
        name: "Yawning Face",
        keywords: "yawn tired bored gaehnen muede",
    },
    EmojiEntry {
        glyph: "🤒",
        name: "Face with Thermometer",
        keywords: "sick ill fever krank fieber",
    },
    EmojiEntry {
        glyph: "🤢",
        name: "Nauseated Face",
        keywords: "sick gross uebelkeit ekel",
    },
    EmojiEntry {
        glyph: "😇",
        name: "Smiling with Halo",
        keywords: "angel innocent engel unschuldig",
    },
    EmojiEntry {
        glyph: "🤓",
        name: "Nerd Face",
        keywords: "nerd geek glasses brille schlau",
    },
    EmojiEntry {
        glyph: "🧐",
        name: "Face with Monocle",
        keywords: "inspect classy monokel pruefen",
    },
    EmojiEntry {
        glyph: "🫡",
        name: "Saluting Face",
        keywords: "salute aye sir salutieren respekt",
    },
    EmojiEntry {
        glyph: "🫠",
        name: "Melting Face",
        keywords: "melt hot awkward schmelzen",
    },
    EmojiEntry {
        glyph: "🤗",
        name: "Hugging Face",
        keywords: "hug umarmen knuddeln",
    },
    EmojiEntry {
        glyph: "🤭",
        name: "Hand Over Mouth",
        keywords: "oops giggle ups kichern",
    },
    EmojiEntry {
        glyph: "🤫",
        name: "Shushing Face",
        keywords: "quiet secret psst leise geheim",
    },
    EmojiEntry {
        glyph: "🤡",
        name: "Clown Face",
        keywords: "clown joke witz",
    },
    EmojiEntry {
        glyph: "💀",
        name: "Skull",
        keywords: "dead rip totenkopf tot",
    },
    EmojiEntry {
        glyph: "👻",
        name: "Ghost",
        keywords: "ghost boo geist halloween",
    },
    EmojiEntry {
        glyph: "🤖",
        name: "Robot",
        keywords: "bot ai roboter ki",
    },
    EmojiEntry {
        glyph: "👽",
        name: "Alien",
        keywords: "ufo space alien ausserirdisch",
    },
    // Gestures & hands
    EmojiEntry {
        glyph: "👍",
        name: "Thumbs Up",
        keywords: "ok yes good like daumen hoch gut super",
    },
    EmojiEntry {
        glyph: "👎",
        name: "Thumbs Down",
        keywords: "no bad dislike daumen runter schlecht",
    },
    EmojiEntry {
        glyph: "👏",
        name: "Clapping Hands",
        keywords: "clap bravo applause klatschen applaus",
    },
    EmojiEntry {
        glyph: "🙌",
        name: "Raising Hands",
        keywords: "yay hooray praise jubeln hurra",
    },
    EmojiEntry {
        glyph: "🙏",
        name: "Folded Hands",
        keywords: "please thanks pray bitte danke",
    },
    EmojiEntry {
        glyph: "🤝",
        name: "Handshake",
        keywords: "deal agree handschlag abgemacht",
    },
    EmojiEntry {
        glyph: "👋",
        name: "Waving Hand",
        keywords: "hi hello bye moin hallo tschuess winken",
    },
    EmojiEntry {
        glyph: "✌️",
        name: "Victory Hand",
        keywords: "peace victory frieden sieg",
    },
    EmojiEntry {
        glyph: "🤞",
        name: "Crossed Fingers",
        keywords: "luck hope daumen druecken glueck",
    },
    EmojiEntry {
        glyph: "👌",
        name: "OK Hand",
        keywords: "ok perfect genau perfekt",
    },
    EmojiEntry {
        glyph: "💪",
        name: "Flexed Biceps",
        keywords: "strong muscle power stark kraft",
    },
    EmojiEntry {
        glyph: "👀",
        name: "Eyes",
        keywords: "look watch see augen schauen gucken",
    },
    EmojiEntry {
        glyph: "🤷",
        name: "Shrug",
        keywords: "shrug idk achselzucken keine ahnung",
    },
    EmojiEntry {
        glyph: "🤦",
        name: "Facepalm",
        keywords: "facepalm doh kopf fassen",
    },
    // Hearts & symbols
    EmojiEntry {
        glyph: "❤️",
        name: "Red Heart",
        keywords: "love heart herz liebe",
    },
    EmojiEntry {
        glyph: "💜",
        name: "Purple Heart",
        keywords: "catppuccin mauve purple heart lila herz",
    },
    EmojiEntry {
        glyph: "💙",
        name: "Blue Heart",
        keywords: "blue heart blaues herz",
    },
    EmojiEntry {
        glyph: "💚",
        name: "Green Heart",
        keywords: "green heart gruenes herz",
    },
    EmojiEntry {
        glyph: "💛",
        name: "Yellow Heart",
        keywords: "yellow heart gelbes herz",
    },
    EmojiEntry {
        glyph: "🧡",
        name: "Orange Heart",
        keywords: "orange heart oranges herz",
    },
    EmojiEntry {
        glyph: "🖤",
        name: "Black Heart",
        keywords: "black dark heart schwarzes herz",
    },
    EmojiEntry {
        glyph: "💔",
        name: "Broken Heart",
        keywords: "sad heartbreak gebrochenes herz",
    },
    EmojiEntry {
        glyph: "✨",
        name: "Sparkles",
        keywords: "magic shiny new clean glitzer funkeln",
    },
    EmojiEntry {
        glyph: "🔥",
        name: "Fire",
        keywords: "hot lit flame feuer heiss krass",
    },
    EmojiEntry {
        glyph: "💯",
        name: "Hundred Points",
        keywords: "100 perfect hundert perfekt",
    },
    EmojiEntry {
        glyph: "🎉",
        name: "Party Popper",
        keywords: "tada celebrate launch feiern konfetti",
    },
    EmojiEntry {
        glyph: "🚀",
        name: "Rocket",
        keywords: "ship launch fast deploy rakete schnell",
    },
    EmojiEntry {
        glyph: "⚡",
        name: "High Voltage",
        keywords: "fast zap lightning blitz schnell strom",
    },
    EmojiEntry {
        glyph: "💡",
        name: "Light Bulb",
        keywords: "idea tip gluehbirne idee tipp",
    },
    EmojiEntry {
        glyph: "⭐",
        name: "Star",
        keywords: "star favorite stern favorit",
    },
    EmojiEntry {
        glyph: "🌟",
        name: "Glowing Star",
        keywords: "glow star leuchtender stern",
    },
    // Status, dev & productivity
    EmojiEntry {
        glyph: "✅",
        name: "Check Mark Button",
        keywords: "done yes pass ok haken fertig erledigt",
    },
    EmojiEntry {
        glyph: "❌",
        name: "Cross Mark",
        keywords: "no fail error wrong kreuz fehler falsch",
    },
    EmojiEntry {
        glyph: "⚠️",
        name: "Warning",
        keywords: "warn alert caution warnung achtung",
    },
    EmojiEntry {
        glyph: "ℹ️",
        name: "Information",
        keywords: "info help hinweis",
    },
    EmojiEntry {
        glyph: "❓",
        name: "Question Mark",
        keywords: "question what fragezeichen frage",
    },
    EmojiEntry {
        glyph: "❗",
        name: "Exclamation Mark",
        keywords: "important alert ausrufezeichen wichtig",
    },
    EmojiEntry {
        glyph: "🐛",
        name: "Bug",
        keywords: "bug issue defect kaefer fehler",
    },
    EmojiEntry {
        glyph: "🔧",
        name: "Wrench",
        keywords: "fix config tool schraubenschluessel reparieren",
    },
    EmojiEntry {
        glyph: "🛠️",
        name: "Hammer and Wrench",
        keywords: "build tools dev werkzeug bauen",
    },
    EmojiEntry {
        glyph: "⚙️",
        name: "Gear",
        keywords: "settings config zahnrad einstellungen",
    },
    EmojiEntry {
        glyph: "💻",
        name: "Laptop",
        keywords: "code computer dev laptop programmieren",
    },
    EmojiEntry {
        glyph: "🖥️",
        name: "Desktop Computer",
        keywords: "monitor screen pc bildschirm",
    },
    EmojiEntry {
        glyph: "⌨️",
        name: "Keyboard",
        keywords: "type keys tastatur tippen",
    },
    EmojiEntry {
        glyph: "🖱️",
        name: "Computer Mouse",
        keywords: "mouse click maus",
    },
    EmojiEntry {
        glyph: "🔒",
        name: "Locked",
        keywords: "lock security ssh private schloss sicher",
    },
    EmojiEntry {
        glyph: "🔓",
        name: "Unlocked",
        keywords: "unlock open offen",
    },
    EmojiEntry {
        glyph: "🔑",
        name: "Key",
        keywords: "key ssh auth password schluessel",
    },
    EmojiEntry {
        glyph: "📦",
        name: "Package",
        keywords: "box release nix crate paket",
    },
    EmojiEntry {
        glyph: "📁",
        name: "File Folder",
        keywords: "folder dir ordner verzeichnis",
    },
    EmojiEntry {
        glyph: "📄",
        name: "Page Facing Up",
        keywords: "file doc document datei dokument",
    },
    EmojiEntry {
        glyph: "📝",
        name: "Memo",
        keywords: "note write edit notiz schreiben",
    },
    EmojiEntry {
        glyph: "📌",
        name: "Pushpin",
        keywords: "pin important anpinnen merken",
    },
    EmojiEntry {
        glyph: "🔍",
        name: "Magnifying Glass",
        keywords: "search find lupe suchen finden",
    },
    EmojiEntry {
        glyph: "🔗",
        name: "Link",
        keywords: "url chain link verknuepfung",
    },
    EmojiEntry {
        glyph: "📊",
        name: "Bar Chart",
        keywords: "stats graph metrics diagramm statistik",
    },
    EmojiEntry {
        glyph: "🧪",
        name: "Test Tube",
        keywords: "test lab experiment reagenzglas",
    },
    EmojiEntry {
        glyph: "🧹",
        name: "Broom",
        keywords: "clean refactor besen aufraeumen",
    },
    EmojiEntry {
        glyph: "🗑️",
        name: "Wastebasket",
        keywords: "trash delete papierkorb loeschen",
    },
    EmojiEntry {
        glyph: "⏱️",
        name: "Stopwatch",
        keywords: "timer fast perf stoppuhr zeit",
    },
    EmojiEntry {
        glyph: "📅",
        name: "Calendar",
        keywords: "date schedule kalender termin",
    },
    EmojiEntry {
        glyph: "🔔",
        name: "Bell",
        keywords: "notify alert glocke benachrichtigung",
    },
    EmojiEntry {
        glyph: "🔇",
        name: "Muted Speaker",
        keywords: "mute silent stumm leise",
    },
    EmojiEntry {
        glyph: "🔊",
        name: "Loud Speaker",
        keywords: "volume audio sound lautstaerke ton",
    },
    EmojiEntry {
        glyph: "🎵",
        name: "Musical Note",
        keywords: "music song audio musik lied",
    },
    EmojiEntry {
        glyph: "🎧",
        name: "Headphone",
        keywords: "audio music kopfhoerer",
    },
    EmojiEntry {
        glyph: "📷",
        name: "Camera",
        keywords: "photo screenshot kamera foto",
    },
    // Nature, weather & food
    EmojiEntry {
        glyph: "☀️",
        name: "Sun",
        keywords: "sun light day bright sonne hell tag",
    },
    EmojiEntry {
        glyph: "🌙",
        name: "Crescent Moon",
        keywords: "moon night dark mond nacht dunkel",
    },
    EmojiEntry {
        glyph: "❄️",
        name: "Snowflake",
        keywords: "nix snow cold ice schneeflocke kalt",
    },
    EmojiEntry {
        glyph: "🌈",
        name: "Rainbow",
        keywords: "rainbow color regenbogen bunt",
    },
    EmojiEntry {
        glyph: "🌧️",
        name: "Cloud with Rain",
        keywords: "rain weather regen wetter",
    },
    EmojiEntry {
        glyph: "🌱",
        name: "Seedling",
        keywords: "grow plant fresh pflanze wachsen",
    },
    EmojiEntry {
        glyph: "🌲",
        name: "Evergreen Tree",
        keywords: "tree forest baum wald",
    },
    EmojiEntry {
        glyph: "🐱",
        name: "Cat Face",
        keywords: "cat kitty catppuccin katze",
    },
    EmojiEntry {
        glyph: "🐶",
        name: "Dog Face",
        keywords: "dog puppy hund",
    },
    EmojiEntry {
        glyph: "🦀",
        name: "Crab",
        keywords: "rust ferris crab krabbe",
    },
    EmojiEntry {
        glyph: "🐧",
        name: "Penguin",
        keywords: "linux tux penguin pinguin",
    },
    EmojiEntry {
        glyph: "☕",
        name: "Hot Beverage",
        keywords: "coffee tea mocha latte kaffee tee",
    },
    EmojiEntry {
        glyph: "🍵",
        name: "Teacup",
        keywords: "tea matcha tee",
    },
    EmojiEntry {
        glyph: "🍺",
        name: "Beer Mug",
        keywords: "beer prost bier",
    },
    EmojiEntry {
        glyph: "🍕",
        name: "Pizza",
        keywords: "pizza food essen",
    },
    EmojiEntry {
        glyph: "🍔",
        name: "Hamburger",
        keywords: "burger food essen",
    },
    EmojiEntry {
        glyph: "🍰",
        name: "Shortcake",
        keywords: "cake birthday kuchen torte",
    },
    // Arrows & misc
    EmojiEntry {
        glyph: "➡️",
        name: "Right Arrow",
        keywords: "arrow right next pfeil rechts",
    },
    EmojiEntry {
        glyph: "⬅️",
        name: "Left Arrow",
        keywords: "arrow left back pfeil links",
    },
    EmojiEntry {
        glyph: "⬆️",
        name: "Up Arrow",
        keywords: "arrow up pfeil hoch",
    },
    EmojiEntry {
        glyph: "⬇️",
        name: "Down Arrow",
        keywords: "arrow down pfeil runter",
    },
    EmojiEntry {
        glyph: "🔄",
        name: "Counterclockwise Arrows",
        keywords: "reload refresh sync neu laden",
    },
    EmojiEntry {
        glyph: "🇩🇪",
        name: "Flag: Germany",
        keywords: "de germany deutschland flagge",
    },
    EmojiEntry {
        glyph: "🇪🇺",
        name: "Flag: European Union",
        keywords: "eu europe europa flagge",
    },
    EmojiEntry {
        glyph: "🇺🇸",
        name: "Flag: United States",
        keywords: "us usa english flagge",
    },
];

/// Searches the emoji catalog by name, English/German keywords, or exact glyph match.
pub fn search_emojis(query: &str) -> Vec<&'static EmojiEntry> {
    let q = query.trim().to_ascii_lowercase();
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
        let name_l = entry.name.to_ascii_lowercase();
        let kw_l = entry.keywords.to_ascii_lowercase();
        let mut total = 0i32;
        let mut matched_all = true;
        for term in &terms {
            if name_l == *term {
                total += 400;
            } else if name_l.starts_with(term) {
                total += 260;
            } else if kw_l.split_whitespace().any(|w| w == *term) {
                total += 220;
            } else if kw_l.split_whitespace().any(|w| w.starts_with(term)) {
                total += 150;
            } else if name_l.contains(term) || kw_l.contains(term) {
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
    }
}

//! What pairing a Bluetooth device asks of the person in front of the screen.
//!
//! BlueZ puts its questions to an agent ([`crate::bt_agent`]); this module is the part of it
//! that needs neither D-Bus nor a window: the questions, the answers and the state of the
//! card the Bluetooth page shows while a device is being paired.

/// A question or instruction from BlueZ, named after what the user has to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairPrompt {
    /// Both sides show a number: is it the same? (`RequestConfirmation`)
    ConfirmPasskey(u32),
    /// Type this number on the device, as keyboards ask for; `entered` digits have arrived
    /// so far. (`DisplayPasskey`)
    TypePasskey { passkey: u32, entered: u16 },
    /// Type this PIN on the device. (`DisplayPinCode`)
    TypePin(String),
    /// The device has a fixed PIN or shows one: enter it here. (`RequestPinCode`)
    EnterPin,
    /// The device shows a number: enter it here. (`RequestPasskey`)
    EnterPasskey,
    /// Nothing to compare, just: pair with this device? (`RequestAuthorization`)
    Authorize,
}

impl PairPrompt {
    /// BlueZ waits for a reply (the `Type…` prompts only show something).
    pub fn wants_answer(&self) -> bool {
        !matches!(self, Self::TypePasskey { .. } | Self::TypePin(_))
    }

    /// The reply is something the user types.
    pub fn wants_input(&self) -> bool {
        matches!(self, Self::EnterPin | Self::EnterPasskey)
    }
}

/// The reply to a [`PairPrompt`] that wants one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairAnswer {
    Accept,
    Pin(String),
    Passkey(u32),
    Reject,
}

/// Longest PIN of legacy pairing.
pub const PIN_MAX_LEN: usize = 16;
/// A passkey is a number below one million, shown with six digits.
pub const PASSKEY_DIGITS: usize = 6;

/// `123456` → `123 456`, zero-padded: devices show all six digits.
pub fn format_passkey(passkey: u32) -> String {
    let digits = format!("{:06}", passkey % 1_000_000);
    format!("{} {}", &digits[..3], &digits[3..])
}

/// A typed passkey: up to six digits, blanks between them are fine.
pub fn parse_passkey(input: &str) -> Option<u32> {
    let digits: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.is_empty()
        || digits.len() > PASSKEY_DIGITS
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    digits.parse().ok()
}

/// A typed PIN: 1 to 16 printable ASCII characters.
pub fn parse_pin(input: &str) -> Option<String> {
    let pin = input.trim();
    let ok = (1..=PIN_MAX_LEN).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_graphic());
    ok.then(|| pin.to_string())
}

/// The card on the Bluetooth page while a device is being paired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairDialog {
    pub mac: String,
    pub name: String,
    /// `None` while the device has not asked for anything (yet, or any more).
    pub prompt: Option<PairPrompt>,
    /// What was typed for a prompt that [`PairPrompt::wants_input`].
    pub input: String,
    /// The typed input was refused by [`Self::accept`].
    pub input_error: bool,
    /// The reply is on its way; BlueZ has not finished the pairing yet.
    pub answered: bool,
    /// Cancel was pressed; the pairing is being called off.
    pub cancelling: bool,
}

impl PairDialog {
    pub fn new(mac: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            mac: mac.into(),
            name: name.into(),
            prompt: None,
            input: String::new(),
            input_error: false,
            answered: false,
            cancelling: false,
        }
    }

    /// BlueZ asks or shows something new: whatever was typed or answered before is void.
    pub fn on_prompt(&mut self, prompt: PairPrompt) {
        self.prompt = Some(prompt);
        self.input.clear();
        self.input_error = false;
        self.answered = false;
    }

    /// BlueZ took its question back (`Cancel`): the device gave up or answered itself.
    pub fn on_prompt_withdrawn(&mut self) {
        self.prompt = None;
        self.input.clear();
        self.input_error = false;
        self.answered = false;
    }

    /// The prompt still waits for the user.
    pub fn awaits_answer(&self) -> bool {
        !self.answered
            && !self.cancelling
            && self.prompt.as_ref().is_some_and(PairPrompt::wants_answer)
    }

    /// Keys go to the input field.
    pub fn awaits_input(&self) -> bool {
        self.awaits_answer() && self.prompt.as_ref().is_some_and(PairPrompt::wants_input)
    }

    /// A typed character; `false` when the field does not take it.
    pub fn push_char(&mut self, c: char) -> bool {
        let fits = match self.prompt {
            Some(PairPrompt::EnterPasskey) if self.awaits_input() => {
                c.is_ascii_digit() && self.input.len() < PASSKEY_DIGITS
            }
            Some(PairPrompt::EnterPin) if self.awaits_input() => {
                c.is_ascii_graphic() && self.input.len() < PIN_MAX_LEN
            }
            _ => false,
        };
        if fits {
            self.input.push(c);
            self.input_error = false;
        }
        fits
    }

    pub fn pop_char(&mut self) -> bool {
        self.input_error = false;
        self.awaits_input() && self.input.pop().is_some()
    }

    /// "Pair"/"Codes match" was pressed: the reply to send, or `None` when there is nothing
    /// to answer or the input is not a PIN/passkey (then [`Self::input_error`] is set).
    pub fn accept(&mut self) -> Option<PairAnswer> {
        if !self.awaits_answer() {
            return None;
        }
        let answer = match self.prompt.as_ref()? {
            PairPrompt::ConfirmPasskey(_) | PairPrompt::Authorize => Some(PairAnswer::Accept),
            PairPrompt::EnterPin => parse_pin(&self.input).map(PairAnswer::Pin),
            PairPrompt::EnterPasskey => parse_passkey(&self.input).map(PairAnswer::Passkey),
            PairPrompt::TypePasskey { .. } | PairPrompt::TypePin(_) => None,
        };
        match answer {
            Some(_) => self.answered = true,
            None => self.input_error = true,
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passkeys_are_shown_with_six_digits() {
        assert_eq!(format_passkey(123456), "123 456");
        assert_eq!(format_passkey(42), "000 042");
        assert_eq!(format_passkey(0), "000 000");
        assert_eq!(format_passkey(999_999), "999 999");
    }

    #[test]
    fn typed_passkeys_and_pins_are_validated() {
        assert_eq!(parse_passkey("123456"), Some(123456));
        assert_eq!(parse_passkey(" 000 042 "), Some(42));
        assert_eq!(parse_passkey("7"), Some(7));
        for bad in ["", "   ", "1234567", "12a456", "-1", "12.5"] {
            assert_eq!(parse_passkey(bad), None, "{bad:?}");
        }

        assert_eq!(parse_pin("0000").as_deref(), Some("0000"));
        assert_eq!(parse_pin(" 1234 ").as_deref(), Some("1234"));
        assert_eq!(
            parse_pin("abcDEF0123456789").as_deref(),
            Some("abcDEF0123456789")
        );
        for bad in ["", "  ", "12345678901234567", "12 34", "pin\u{e4}"] {
            assert_eq!(parse_pin(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn confirmation_is_answered_once() {
        let mut d = PairDialog::new("AA:BB:CC:DD:EE:FF", "Pixel 9");
        assert!(!d.awaits_answer());
        assert_eq!(d.accept(), None, "nothing was asked yet");

        d.on_prompt(PairPrompt::ConfirmPasskey(123456));
        assert!(d.awaits_answer() && !d.awaits_input());
        assert!(!d.push_char('1'), "nothing to type for a confirmation");
        assert_eq!(d.accept(), Some(PairAnswer::Accept));
        assert!(d.answered && !d.awaits_answer());
        assert_eq!(d.accept(), None, "a second click sends nothing");

        d.on_prompt(PairPrompt::Authorize);
        assert_eq!(d.accept(), Some(PairAnswer::Accept));
    }

    #[test]
    fn pin_entry_takes_what_a_pin_can_hold() {
        let mut d = PairDialog::new("AA:BB:CC:DD:EE:FF", "Old Headset");
        d.on_prompt(PairPrompt::EnterPin);
        assert!(d.awaits_input());
        assert_eq!(d.accept(), None);
        assert!(d.input_error, "an empty PIN is refused");
        assert!(!d.answered);

        for c in "0000".chars() {
            assert!(d.push_char(c));
        }
        assert!(!d.input_error, "typing clears the error");
        assert!(!d.push_char(' '));
        assert!(!d.push_char('\u{e4}'));
        assert!(d.pop_char());
        assert!(d.push_char('1'));
        assert_eq!(d.accept(), Some(PairAnswer::Pin("0001".into())));
        assert!(!d.push_char('2'), "sent: the field is closed");

        d.on_prompt(PairPrompt::EnterPin);
        assert!(d.input.is_empty(), "a new question starts empty");
        for _ in 0..PIN_MAX_LEN {
            assert!(d.push_char('x'));
        }
        assert!(!d.push_char('x'));
    }

    #[test]
    fn passkey_entry_takes_six_digits() {
        let mut d = PairDialog::new("AA:BB:CC:DD:EE:FF", "Car");
        d.on_prompt(PairPrompt::EnterPasskey);
        assert!(!d.push_char('a'));
        for c in "004200".chars() {
            assert!(d.push_char(c));
        }
        assert!(!d.push_char('7'));
        assert_eq!(d.accept(), Some(PairAnswer::Passkey(4200)));
    }

    #[test]
    fn shown_codes_need_no_answer_and_follow_the_typing() {
        let mut d = PairDialog::new("AA:BB:CC:DD:EE:FF", "Keyboard K380");
        d.on_prompt(PairPrompt::TypePasskey {
            passkey: 987654,
            entered: 0,
        });
        assert!(!d.awaits_answer());
        assert_eq!(d.accept(), None);
        assert!(!d.input_error);
        d.on_prompt(PairPrompt::TypePasskey {
            passkey: 987654,
            entered: 3,
        });
        assert_eq!(
            d.prompt,
            Some(PairPrompt::TypePasskey {
                passkey: 987654,
                entered: 3
            })
        );
        d.on_prompt(PairPrompt::TypePin("4711".into()));
        assert!(!d.awaits_answer());
    }

    #[test]
    fn withdrawn_and_cancelled_prompts_take_no_answer() {
        let mut d = PairDialog::new("AA:BB:CC:DD:EE:FF", "Pixel 9");
        d.on_prompt(PairPrompt::EnterPasskey);
        d.push_char('1');
        d.on_prompt_withdrawn();
        assert_eq!(d.prompt, None);
        assert!(d.input.is_empty());
        assert_eq!(d.accept(), None);

        d.on_prompt(PairPrompt::ConfirmPasskey(1));
        d.cancelling = true;
        assert!(!d.awaits_answer());
        assert_eq!(d.accept(), None);
    }
}

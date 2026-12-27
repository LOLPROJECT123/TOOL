//! What the sign says about a session, and handing that to the sign.

use super::desk::Sign;
use super::session::Session;
use super::state::*;
use super::types::*;
use super::watch::Watch;

/// The sign's last line, always.
pub(in crate::hands) const PAUSES: &str = "Touching the mouse or keyboard pauses.";

impl Session {
    /// What the sign shows, or `None` when there is no sign.
    pub fn view(&self) -> Option<SignView> {
        let apps = self.apps().iter().map(|a| app_name(&a.exe)).collect::<Vec<_>>().join(", ");
        let mut lines = Vec::new();
        let nothing = self.apps().is_empty();
        let status = match self.state() {
            State::Off => return None,
            State::Armed { .. } => {
                let what = if nothing { " nothing".to_string() } else { format!(": {apps}") };
                let minutes = self.time_limit().as_secs() / 60;
                format!("TOOL will control{what}. {minutes} minutes. Press Ctrl+Alt+Enter to start.")
            }
            State::HandBack { .. } => GOES_ON.to_string(),
            State::On if nothing => "On: nothing to control".to_string(),
            State::On => format!("TOOL is controlling {apps}"),
            State::Held { why, pending } => {
                match pending {
                    Some(Pending::Card(card)) => lines.push(card.shown().to_string()),
                    Some(Pending::Free(waiting)) => lines.push(waiting.line.clone()),
                    None => {}
                }
                match why {
                    Why::Card | Why::StepWaiting | Why::AskedOwner | Why::NotInFront => Refusal::Waiting.to_string(),
                    Why::OwnerInput | Why::HandBackTooLong => Refusal::UsingComputer.to_string(),
                    Why::OwnerPause | Why::ThreeNos => "Paused".to_string(),
                }
            }
        };
        lines.extend(self.notice().map(Refusal::to_string));
        let (yes, no) = match self.state() {
            State::Armed { .. } => (Some(SignAnswer::Start), None),
            State::Held { pending: Some(Pending::Card(card)), .. } => {
                (Some(SignAnswer::Yes(card.id())), Some(SignAnswer::No(card.id())))
            }
            State::Held { .. } => (Some(SignAnswer::Continue), None),
            _ => (None, None),
        };
        Some(SignView { status, lines, yes, no })
    }

    /// Shows the sign, ending with the stop key that could be set up and what
    /// pauses, and keeps since when what there is to answer has been on the
    /// screen.
    pub fn draw(&mut self, sign: &dyn Sign, watch: &dyn Watch) {
        match self.view() {
            Some(mut view) => {
                view.lines.extend(watch.stop_key().map(|key| format!("Stop: {}.", key.name())));
                view.lines.push(PAUSES.to_string());
                let on_screen = sign.show(&view);
                self.sign_shows(on_screen);
            }
            None => sign.hide(),
        }
    }
}

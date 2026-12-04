//! In-memory menus. Only the bot can turn an opaque button handle into a read query.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use bosun_notify::telegram::{IncomingCallback, InlineButton};
use bosun_store::BoardPagePosition;

use super::{Command, delivery_report::Window, random_hex, report};

const MAX_MENUS: usize = 64;
const LIFETIME: Duration = Duration::from_mins(5);
const TAP_GAP: Duration = Duration::from_secs(1);
pub(super) const DISMISSED: &str = "This button is unavailable.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Owner {
    pub(super) chat_id: i64,
    pub(super) sender_id: i64,
}

#[derive(Clone, Copy)]
pub(super) enum View {
    Queue,
    Attention,
    Status,
    Tokens,
    Batch,
    Delivery(Window),
}

impl View {
    pub(super) fn command(self, repo: Option<&str>) -> Command<'_> {
        match self {
            Self::Queue => Command::Board(report::Command::Queue(None)),
            Self::Attention => Command::Board(report::Command::Attention(None)),
            Self::Status => Command::Status,
            Self::Tokens => Command::Tokens,
            Self::Batch => Command::Batch(repo),
            Self::Delivery(window) => Command::Delivery(window, repo),
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Select(View),
    Refresh,
    Next,
}

#[derive(Clone, Copy)]
pub(super) struct Selection {
    pub(super) view: View,
    pub(super) page: report::Page,
}

#[derive(Clone)]
pub(super) struct Keyboard {
    buttons: Vec<(Action, &'static str, String)>,
}

impl Keyboard {
    pub(super) fn new() -> Result<Self, getrandom::Error> {
        let buttons = [
            (Action::Select(View::Queue), "Queue"),
            (Action::Select(View::Attention), "Attention"),
            (Action::Select(View::Status), "Status"),
            (Action::Select(View::Tokens), "Tokens"),
            (Action::Select(View::Delivery(Window::Week)), "Delivery 7d"),
            (
                Action::Select(View::Delivery(Window::ThirtyDays)),
                "Delivery 30d",
            ),
            (Action::Select(View::Batch), "Batch check"),
            (Action::Refresh, "Refresh"),
            (Action::Next, "Next page"),
        ]
        .into_iter()
        .map(|(action, label)| Ok((action, label, random_hex()?)))
        .collect::<Result<_, _>>()?;
        Ok(Self { buttons })
    }

    pub(super) fn markup(&self, selected: Option<Selection>) -> Vec<Vec<InlineButton<'_>>> {
        let mut rows = self
            .buttons
            .chunks(2)
            .map(|row| {
                row.iter()
                    .filter(|(action, _, _)| match action {
                        Action::Select(_) => true,
                        Action::Refresh => selected.is_some(),
                        Action::Next => selected.is_some_and(|s| s.page.next.is_some()),
                    })
                    .map(|(_, text, callback_data)| InlineButton {
                        text,
                        callback_data,
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        rows.retain(|row| !row.is_empty());
        rows
    }
}

pub(super) struct Menu {
    owner: Owner,
    message_id: i64,
    expires: Instant,
    pub(super) keyboard: Keyboard,
    pub(super) selected: Option<Selection>,
    pub(super) repo: Option<String>,
}

impl Menu {
    fn navigate(&self, data: &str) -> Option<(View, Option<BoardPagePosition>)> {
        let (action, _, _) = self
            .keyboard
            .buttons
            .iter()
            .find(|(_, _, handle)| handle == data)?;
        match action {
            Action::Select(view) => Some((*view, None)),
            Action::Refresh => self.selected.map(|s| (s.view, s.page.after)),
            // A tap from the previously rendered keyboard can arrive on the last page.
            Action::Next => self
                .selected
                .map(|s| (s.view, s.page.next.or(s.page.after))),
        }
    }
}

pub(super) struct Menus {
    lifetime: Duration,
    entries: VecDeque<Menu>,
    last_tap: HashMap<i64, Instant>,
}

impl Default for Menus {
    fn default() -> Self {
        Self::new(LIFETIME)
    }
}

impl Menus {
    pub(super) fn new(lifetime: Duration) -> Self {
        Self {
            lifetime,
            entries: VecDeque::new(),
            last_tap: HashMap::new(),
        }
    }

    pub(super) fn insert(
        &mut self,
        owner: Owner,
        message_id: i64,
        keyboard: Keyboard,
        repo: Option<&str>,
    ) {
        let now = Instant::now();
        self.entries.retain(|entry| entry.expires > now);
        if self.entries.len() == MAX_MENUS {
            self.entries.pop_front();
        }
        self.entries.push_back(Menu {
            owner,
            message_id,
            expires: now + self.lifetime,
            keyboard,
            selected: None,
            repo: repo.map(str::to_owned),
        });
    }

    pub(super) fn admit(
        &mut self,
        owner: Owner,
        callback: &IncomingCallback,
    ) -> Option<(usize, View, Option<BoardPagePosition>)> {
        let message_id = callback.message.as_ref()?.message_id?;
        let data = callback.data.as_deref()?;
        let now = Instant::now();
        self.entries.retain(|entry| entry.expires > now);
        self.last_tap
            .retain(|_, last| now.duration_since(*last) < TAP_GAP);
        if self.last_tap.contains_key(&owner.sender_id) {
            return None;
        }
        for (index, entry) in self.entries.iter().enumerate() {
            // Mutant (`mutant_follow_tg_menu_cross_user`): a different admitted user can use the handle.
            // Mutant (`mutant_next_tg_batch_accepts_other_chat`): admit the batch handle in another chat.
            if entry.message_id == message_id
                && let Some((view, after)) = entry.navigate(data)
                && (entry.owner == owner
                    || bosun_mutant::mutant!("mutant_follow_tg_menu_cross_user")
                    || (matches!(view, View::Batch)
                        && bosun_mutant::mutant!("mutant_next_tg_batch_accepts_other_chat")))
            {
                return Some((index, view, after));
            }
        }
        None
    }

    pub(super) fn record_tap(&mut self, owner: Owner) {
        self.last_tap.insert(owner.sender_id, Instant::now());
    }

    pub(super) fn entry(&mut self, index: usize) -> &mut Menu {
        &mut self.entries[index]
    }
}

#[cfg(test)]
mod tests {
    use bosun_notify::telegram::CallbackMessage;

    use super::*;

    #[test]
    fn telegram_follow_menu_evicts_the_oldest_handles_at_capacity() {
        let mut menus = Menus::default();
        let owner = Owner {
            chat_id: 17,
            sender_id: 17,
        };
        let mut callback = IncomingCallback {
            id: "synthetic-query".to_owned(),
            sender_id: owner.sender_id,
            message: Some(CallbackMessage {
                chat_id: owner.chat_id,
                private: true,
                message_id: Some(1),
            }),
            data: None,
        };
        for id in 1..=i64::try_from(MAX_MENUS).unwrap() + 1 {
            let keyboard = Keyboard::new().unwrap();
            if id == 1 {
                callback.data = Some(keyboard.buttons[0].2.clone());
            }
            menus.insert(owner, id, keyboard, None);
        }
        assert_eq!(menus.entries.len(), MAX_MENUS);
        assert!(menus.admit(owner, &callback).is_none());
        let latest = menus.entries.back().unwrap();
        callback.message.as_mut().unwrap().message_id = Some(latest.message_id);
        callback.data = Some(latest.keyboard.buttons[0].2.clone());
        assert!(menus.admit(owner, &callback).is_some());
    }
}

//! Opening a song of the PC this one operates (UI-391): the card 「曲を開いています」, where and
//! as this PC's own opening shows it, while the song is on its way. Once the song shows, its
//! plug-ins' states and the like still arrive ([`Opening::Extras`]) and nothing waits for them.
//! The host takes no 「中止」, so the card has none.

use std::time::Instant;

use xirius_design::{FontSize, Weight};

use super::Opening;
use crate::draw::Pen;
use crate::studio::{Geometry, Studio};

/// What a song asked of the host is called on the card until it is open.
pub const NEW_SONG: &str = "新しい曲";

/// A song asked of the host, until it is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FarOpen {
    /// The song's name as the host's list said it.
    pub name: String,
    /// When the host said it was opening it: the card waits as this PC's own does.
    pub since: Option<Instant>,
    /// The whole songs that had come when it was asked for: one more, and it is here. A small
    /// song is, between two frames, before this screen ever saw it opening.
    pub came: u64,
}

/// What the card says under its title: where the song is, and how much of it has come.
pub fn detail(opening: Opening, pc: &str) -> String {
    match opening {
        Opening::Song { received, total } if total > 0 => format!(
            "受け取り {} / {}",
            crate::about::size_text(received.min(total)),
            crate::about::size_text(total)
        ),
        Opening::Song { .. } => "受け取り".into(),
        // Failed holds nothing: no card says it.
        Opening::Asked | Opening::Extras { .. } | Opening::Failed => format!("{pc} で読み込み"),
    }
}

impl Studio {
    /// The host's song is on its way: the screen takes nothing meanwhile (the card says so).
    /// Once it shows, what still arrives stops nothing.
    pub(crate) fn remote_opening_holds(&self) -> bool {
        // A link lost meanwhile shows its own card, and the song does not come.
        self.remote_ready()
            && matches!(
                self.remote_src().opening(),
                Some(Opening::Asked | Opening::Song { .. })
            )
    }

    /// The card while it shows: (the song's name, what it says under the title).
    pub(crate) fn remote_opening_card(&self, now: Instant) -> Option<(String, String)> {
        if !self.remote_opening_holds() {
            return None;
        }
        let far = self.remote_view.far_open.as_ref()?;
        let since = far.since?;
        if now.saturating_duration_since(since) < crate::wait::OVERLAY_AFTER {
            return None;
        }
        let pc = self.remote_link().map(|(_, pc)| pc).unwrap_or_default();
        let opening = self.remote_src().opening()?;
        let detail = match self.remote_src().waits() {
            // The PC's name is cut, never what is done there.
            Some((other, closing)) => {
                let w = crate::opening_view::CARD_TEXT_W;
                let rest = crate::elsewhere::waits_text(closing);
                crate::draw::around("", &other, rest, w, |t| {
                    crate::fonts::measure(t, FontSize::Body, Weight::Regular)
                })
            }
            None => detail(opening, &pc),
        };
        Some((far.name.clone(), detail))
    }

    /// Once a frame: the host said it opens a song, or it is open. An open song takes the
    /// start screen's place, whether it was seen opening or came between two frames. True when
    /// the screen changed.
    pub(crate) fn remote_opening_tick(&mut self, now: Instant) -> bool {
        let came = self.remote_src().songs_came();
        if self
            .remote_view
            .far_open
            .as_ref()
            .is_some_and(|f| f.came != came)
        {
            self.remote_view.far_open = None;
            if self.home.as_ref().is_some_and(|h| h.host.is_some()) {
                self.home = None;
            }
            return true;
        }
        if self.remote_opening_holds() {
            // An opening not asked here (the host's own) shows the card without a name.
            let far = self.remote_view.far_open.get_or_insert_with(|| FarOpen {
                name: String::new(),
                since: None,
                came,
            });
            // The spinner turns and the card comes after its wait.
            far.since.get_or_insert(now);
            return true;
        }
        // It could not open, was called off or its link was lost: the start screen stays as it
        // was. One only just asked for is waited for.
        let ended = self.remote_src().opening() == Some(Opening::Failed)
            || self
                .remote_view
                .far_open
                .as_ref()
                .is_some_and(|f| f.since.is_some());
        ended && self.remote_view.far_open.take().is_some()
    }

    /// A song of the host was asked for: its name goes on the card.
    pub(crate) fn remote_asked_open(&mut self, name: String) {
        self.remote_view.far_open = Some(FarOpen {
            name,
            since: None,
            came: self.remote_src().songs_came(),
        });
    }
}

/// The card, painted as this PC's opening paints it. True while the screen is held (the card
/// shows, or waits to).
pub fn paint(pen: &mut Pen, s: &Studio, g: &Geometry) -> bool {
    if !s.remote_opening_holds() {
        return false;
    }
    let Some((name, detail)) = s.remote_opening_card(crate::wait::now()) else {
        return true;
    };
    crate::cleanup_dialog::paint_veil(pen, g);
    crate::opening_view::paint_face(pen, s, g, crate::opening::TITLE, &detail, &name);
    true
}

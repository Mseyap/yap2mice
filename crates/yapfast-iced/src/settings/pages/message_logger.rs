//! Message Logger: what the chat keeps of deleted and edited messages, and
//! the `MsgLogData` folder that saves messages and their pictures, GIFs and
//! videos for the servers and channels listed.

use iced::Element;

use super::{Pref, pref};
use crate::settings::{Card, Event, Key, Page};
use crate::{
    app::Message,
    controls::{Kind, action, choices},
    form::{self},
    pictures::Icon,
};

/// The sizes a kind of file may be, as Settings chooses them.
const SIZES: [&str; 5] = ["5 MB", "25 MB", "100 MB", "500 MB", "No limit"];

impl<'a> Page<'a> {
    pub(in crate::settings) fn message_logger_page(self) -> Element<'a, Message> {
        let look = self.cx.look;
        let theme = look.theme;
        let prefs = &self.cx.layout.prefs;
        let ink = crate::theme::rgb(theme.text);
        let chat = self
            .card(Card::LogChat)
            .push(self.flip(Key::KeepDeleted, prefs.keep_deleted, Pref::KeepDeleted))
            .push(self.flip(Key::KeepEdits, prefs.keep_edits, Pref::KeepEdits))
            .push(self.flip(Key::LogBots, prefs.log_bots, Pref::LogBots));
        let size = |label: &'static str, current: Option<i32>, unset, make: fn(usize) -> Pref| {
            form::setting(label)
                .below(choices(
                    theme,
                    &SIZES,
                    current.unwrap_or(unset).clamp(0, 4) as usize,
                    move |index| pref(make(index)),
                ))
                .view(look)
        };
        let folder = self
            .card(Card::LogFolder)
            .push(self.flip(Key::Archive, prefs.archive, Pref::Archive))
            .push(size(
                "Largest picture to save",
                prefs.log_image_size,
                1,
                Pref::LogImageSize,
            ))
            .push(size(
                "Largest GIF to save",
                prefs.log_gif_size,
                1,
                Pref::LogGifSize,
            ))
            .push(size(
                "Largest video to save",
                prefs.log_video_size,
                2,
                Pref::LogVideoSize,
            ));
        let missed = self.card(Card::LogMissed).push(self.flip(
            Key::LogCatchUp,
            prefs.log_catch_up.unwrap_or(true),
            Pref::LogCatchUp,
        ));
        let deleted_log = action(
            theme,
            "Open logs",
            Kind::Plain,
            Some(crate::app::settings(Event::OpenDeletedLog)),
        )
        .icon(look.icon(Icon::History, 18, ink));
        let places = form::section("Servers and channels")
            .push(
                form::setting("Which are logged")
                    .hint("Right-click a server or channel and choose Message log to list it.")
                    .below(choices(
                        theme,
                        &["Log all but listed", "Log only listed"],
                        usize::from(self.cx.state.log_whitelist),
                        |index| pref(Pref::LogMode(index)),
                    ))
                    .view(look),
            )
            .push(
                form::setting("Deleted servers and channels")
                    .hint("What the log holds of a channel or server that was deleted, or that you left. A server's logs also list its deleted channels.")
                    .end(deleted_log)
                    .view(look),
            );
        form::sections(
            chat.view(look)
                .into_iter()
                .chain(folder.view(look))
                .chain(missed.view(look))
                .chain(places.view(look)),
        )
    }
}

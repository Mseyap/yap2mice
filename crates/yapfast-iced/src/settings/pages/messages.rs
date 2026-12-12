//! Messages: how messages show, what sending one tells others, and the
//! shortcuts around them.

use iced::{Element, widget::text};

use super::{Pref, message_size};
use crate::settings::{Card, Key, Page};
use crate::{app::Message, form};

impl<'a> Page<'a> {
    /// What Yapfast sends in place of what Discord asks Nitro for, and the
    /// GIF picker's Tenor: each off until turned on.
    fn nitro_switches(self) -> Vec<Element<'a, Message>> {
        let prefs = &self.cx.layout.prefs;
        let mut switches = vec![
            self.flip(
                "Free emoji",
                "Emoji from any server go as links to their pictures, which Discord shows as the pictures. Only what Yapfast sends: people on other clients see ordinary messages.",
                prefs.free_emoji,
                Pref::FreeEmoji,
            ),
            self.flip(
                "Free stickers",
                "Stickers from any server go as their pictures, where Discord refuses them. Animated Lottie stickers only go as stickers.",
                prefs.free_stickers,
                Pref::FreeStickers,
            ),
            self.flip(
                "Send large files as clips",
                "A file over your file limit, up to 100 MB, goes as a clip, which Discord allows without Nitro. An MP4 or MOV goes as it is, an MP3 as a video that plays it, and a picture of 10 MB or more turned into a video: a still shows for two seconds and a GIF plays. Any other file goes zipped behind a short silent video, and whoever downloads it takes .mp4 off its name.",
                prefs.clip_bypass,
                Pref::ClipBypass,
            ),
            self.flip(
                "Find GIFs on Tenor",
                "The GIF picker searches Tenor's website instead of Discord's picker, which uses Klipy now. A GIF goes as its Tenor link. Yapfast asks tenor.com without your Discord login.",
                prefs.tenor_gifs,
                Pref::TenorGifs,
            ),
        ];
        if prefs.clip_bypass {
            switches.push(self.flip(
                "Send every video as a clip",
                "Also sends MP4 and MOV videos under your file limit as clips, which show as clips in the chat.",
                prefs.force_clip,
                Pref::ForceClip,
            ));
        }
        switches
    }

    pub(in crate::settings) fn messages_page(self) -> Element<'a, Message> {
        let look = self.cx.look;
        let theme = look.theme;
        let layout = self.cx.layout;
        let prefs = &layout.prefs;
        let preview = self.sample(vec![
            text("Thinking co-op after nine, if people are up for it.")
                .size(message_size(prefs))
                .color(theme.text)
                .into(),
        ]);
        let networks = if cfg!(feature = "matrix") && self.linked() {
            "Discord and Matrix show"
        } else if cfg!(feature = "matrix") {
            "Matrix shows"
        } else {
            "Discord shows"
        };
        let typing = self
            .row(Key::ShareTyping)
            .hint(format!(
                "{networks} \"typing...\" while you write. Others still show here when they type."
            ))
            .switch(
                theme,
                prefs.share_typing.unwrap_or(true),
                Some(super::pref(Pref::ShareTyping(
                    !prefs.share_typing.unwrap_or(true),
                ))),
            )
            .view(look);
        // Discord's Show user avatars: Compact's alone, so in Default it
        // shows on and can't change, and says where Compact is.
        let compact = prefs.message_display_compact;
        let avatars = self
            .row(Key::CompactAvatars)
            .off((!compact).then_some(
                "To hide avatars, go to Accessibility and select Compact under Chat Message Display.",
            ))
            .switch(
                theme,
                !compact || prefs.display_compact_avatars,
                compact.then(|| super::pref(Pref::CompactAvatars(!prefs.display_compact_avatars))),
            )
            .view(look);
        let display = self
            .card(Card::MessageDisplay)
            .push(self.flip(
                Key::LinkPreviews,
                prefs.link_previews.unwrap_or(true),
                Pref::LinkPreviews,
            ))
            .push(avatars)
            .push(self.flip(Key::CollapseLong, layout.collapse_long, Pref::CollapseLong))
            .push(self.flip(
                Key::BoostGems,
                prefs.boost_gems.unwrap_or(true),
                Pref::BoostGems,
            ));
        let sending = self
            .card(Card::MessageSending)
            .push(typing)
            .push(self.flip(
                Key::ReplyPing,
                prefs.reply_ping.unwrap_or(true),
                Pref::ReplyPing,
            ))
            .push(self.flip(
                Key::StripTracking,
                prefs.strip_tracking.unwrap_or(true),
                Pref::StripTracking,
            ));
        let shortcuts = self
            .card(Card::MessageShortcuts)
            .push(self.flip(Key::PeekChannels, layout.peek_channels, Pref::PeekChannels))
            .push(self.flip(
                Key::ReactionDigits,
                layout.reaction_digits,
                Pref::ReactionDigits,
            ))
            .push(self.flip(
                Key::DmSearchSwitcher,
                layout.dm_search_switcher,
                Pref::DmSearchSwitcher,
            ));
        form::sections(
            std::iter::once(preview)
                .chain(display.view(look))
                .chain(sending.view(look))
                .chain(shortcuts.view(look))
                .chain(self.bypass_card()),
        )
    }

    /// What Yapfast sends in place of what Discord asks Nitro for, and the
    /// GIF picker's Tenor: each off until turned on, and only with Discord
    /// linked.
    fn bypass_card(self) -> Option<Element<'a, Message>> {
        if !self.linked() {
            return None;
        }
        let prefs = &self.cx.layout.prefs;
        let mut card = self
            .card(Card::Bypasses)
            .push(self.flip(Key::FreeEmoji, prefs.free_emoji, Pref::FreeEmoji))
            .push(self.flip(Key::FreeStickers, prefs.free_stickers, Pref::FreeStickers))
            .push(self.flip(Key::ClipBypass, prefs.clip_bypass, Pref::ClipBypass));
        if prefs.clip_bypass {
            card = card.push(self.flip(Key::ForceClip, prefs.force_clip, Pref::ForceClip));
        }
        card.push(self.flip(Key::TenorGifs, prefs.tenor_gifs, Pref::TenorGifs))
            .view(self.cx.look)
    }
}

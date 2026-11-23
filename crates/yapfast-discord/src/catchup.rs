//! Reading what channels got while Yapfast wasn't there to log it: messages
//! posted while it was closed, or while its connection was down for good.
//!
//! The message log ([`crate::msglog`]) writes what arrives while Yapfast
//! runs, and a page of history it loads as a channel is opened. A channel
//! nobody opens would miss the rest, and a message posted then and deleted
//! later would have no words to show. As Yapfast connects, this looks at the
//! DMs, channels and threads this account can read that were chosen for the
//! log by name (*Log only listed*, [`msglog::selected`]; with *Log all but
//! listed* nothing is chosen, so nothing is asked for), with the newest
//! message Discord says each has, against the newest the log has a line of
//! ([`msglog::newest`]), and asks for what the log lacks, newest first, up to
//! [`PAGES`] pages of [`PAGE`] messages for a channel with a log and one page
//! for a channel with none, which it starts for [`NEW_MOST`] channels a
//! connection.
//!
//! It is slow on purpose: one request every [`PAUSE`], after [`START`], the
//! DMs first and then the channels with the newest messages first, and it
//! stops after [`FAILED_MOST`] failures in a row or Discord's first 429, to
//! try again at the next connection. Discord's own limits ([`crate::limits`])
//! apply to each request as to any. Nothing is held between channels: a
//! channel's missed messages are held until they're written, then let go.

use std::{sync::Arc, time::Duration};

use crate::{
    api::{Api, PAGE, Refused, Span},
    message::{self, Message},
    msglog,
};

/// How long after connecting it starts, so what the window asks for first
/// goes first.
const START: Duration = Duration::from_secs(30);
/// Between one request and the next.
const PAUSE: Duration = Duration::from_millis(1500);
/// How many pages of a channel the log has lines of it asks for.
const PAGES: usize = 10;
/// How many pages of a channel the log has no line of it asks for, and how
/// many such channels it starts in a connection.
const FIRST_PAGES: usize = 1;
const NEW_MOST: usize = 100;
/// Requests that fail one after another before it stops for the connection.
const FAILED_MOST: usize = 3;

/// A channel the log may have missed messages of.
pub(crate) struct Target {
    /// Its server's id and name, none for a DM.
    pub guild: Option<Arc<str>>,
    pub server: Option<Arc<str>>,
    pub channel: String,
    pub name: String,
    /// Its newest message, as Discord said as the session connected.
    pub last: u64,
}

/// A catch-up going on; it ends with the session that started it.
pub(crate) struct Running(tokio::task::AbortHandle);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Starts reading `targets`, DMs first and then the rest as they're given,
/// unless the log doesn't catch up or has nothing to look at.
pub(crate) fn start(api: Arc<Api>, targets: Vec<Target>) -> Option<Running> {
    if targets.is_empty() || !msglog::catching_up() {
        return None;
    }
    Some(Running(tokio::spawn(run(api, targets)).abort_handle()))
}

async fn run(api: Arc<Api>, targets: Vec<Target>) {
    tokio::time::sleep(START).await;
    let (mut fresh, mut failed, mut looked, mut logged) = (0, 0, 0, 0);
    for target in targets {
        if !msglog::catching_up() {
            break;
        }
        // The rules may have changed since the list was made.
        if !msglog::selected(target.guild.as_deref(), &target.channel) {
            continue;
        }
        // Reading a log's end is cheap, but not thousands at once.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let channel = target.channel.clone();
        let newest = tokio::task::spawn_blocking(move || msglog::newest(&channel))
            .await
            .ok()
            .flatten();
        let pages = match newest {
            // The log has the newest message already.
            Some(newest) if newest >= target.last => continue,
            Some(_) => PAGES,
            None if fresh < NEW_MOST => {
                fresh += 1;
                FIRST_PAGES
            }
            None => continue,
        };
        looked += 1;
        match missed(&api, &target.channel, newest.unwrap_or_default(), pages).await {
            Ok(messages) => {
                failed = 0;
                if messages.is_empty() {
                    continue;
                }
                logged += messages.len();
                if let (Some(guild), Some(server)) = (&target.guild, &target.server) {
                    msglog::place(guild, &target.channel, || {
                        Some((server.to_string(), target.name.clone()))
                    });
                }
                msglog::backfill(target.guild.as_deref(), &target.channel, messages);
            }
            Err(error) => {
                tracing::debug!(%error, channel = %target.channel, "could not read a channel's missed messages");
                failed += 1;
                let limited = error
                    .downcast_ref::<Refused>()
                    .is_some_and(Refused::rate_limited);
                if limited || failed >= FAILED_MOST {
                    break;
                }
            }
        }
    }
    tracing::info!(
        looked,
        logged,
        "read the messages channels got while Yapfast wasn't there"
    );
}

/// The messages of `channel` newer than `newest`, newest page first, up to
/// `pages` of them.
async fn missed(
    api: &Api,
    channel: &str,
    newest: u64,
    pages: usize,
) -> anyhow::Result<Vec<Message>> {
    let mut found = Vec::new();
    let mut before: Option<String> = None;
    for _ in 0..pages {
        tokio::time::sleep(PAUSE).await;
        let span = match &before {
            Some(id) => Span::Before(id),
            None => Span::Latest,
        };
        let values = api.messages(channel, span).await?;
        let oldest = values
            .iter()
            .filter_map(|value| value["id"].as_str()?.parse::<u64>().ok())
            .min();
        found.extend(
            values
                .iter()
                .filter_map(message::parse)
                .filter(|message| message.order() > newest),
        );
        if !more(newest, oldest, values.len()) {
            break;
        }
        before = oldest.map(|id| id.to_string());
    }
    Ok(found)
}

/// Whether a page of `count` messages whose oldest is `oldest` leaves more of
/// what's newer than `newest` to ask for: it was full, and went no further
/// back than what the log has.
fn more(newest: u64, oldest: Option<u64>, count: usize) -> bool {
    count >= PAGE && oldest.is_some_and(|oldest| oldest > newest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_asks_for_another_page_only_while_a_full_one_hasnt_reached_the_log() {
        // A short page is the channel's start.
        assert!(!more(100, Some(500), PAGE - 1));
        // A full page that still has messages newer than the log's: more.
        assert!(more(100, Some(500), PAGE));
        // One that reached the log's newest message: done.
        assert!(!more(100, Some(100), PAGE));
        assert!(!more(100, Some(50), PAGE));
        // A channel with no log: a full page asks for the next while pages last.
        assert!(more(0, Some(1), PAGE));
        // A page of nothing.
        assert!(!more(0, None, 0));
    }
}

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
//! for a channel with none, which it starts for [`NEW_MOST`] channels a pass.
//!
//! It is slow on purpose: one request every [`PAUSE`], after [`START`], the
//! DMs first and then the channels with the newest messages first, and it
//! stops after [`FAILED_MOST`] failures in a row or Discord's first 429, to
//! try again at the next pass, which comes every [`REPEAT`] for as long as the
//! connection lasts and leaves alone what an earlier one asked about unless
//! Discord has a newer message there since. Discord's own limits ([`crate::limits`])
//! apply to each request as to any. Nothing is held between channels: a
//! channel's missed messages are held until they're written, then let go,
//! but for those with a picture, GIF or video to keep, which stay until the
//! log has downloaded it ([`msglog::backfill_with_media`], with the media
//! switch on; one file at a time or two, apart from Discord's API limits).
//!
//! What it is doing is kept in [`status`], for the Catch-up tab of the
//! message log's window: the place it is reading now, how many it has gone
//! through, and the last [`LINES`] things that happened.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use crate::{
    api::{Api, PAGE, Refused, Span},
    message::{self, Message},
    msglog,
};

/// How long after connecting it starts, so what the window asks for first
/// goes first.
pub(crate) const START: Duration = Duration::from_secs(30);
/// How often another pass begins while the session lasts, unless the last is
/// still going. A pass that finds the log has what Discord says is newest
/// asks for nothing, and one that asked about a channel leaves it alone until
/// Discord has a newer message there, so it costs a comparison of numbers; the
/// pause between requests ([`PAUSE`]) is what limits the rate at Discord.
pub(crate) const REPEAT: Duration = Duration::from_secs(60);
/// Between one request and the next.
const PAUSE: Duration = Duration::from_millis(1500);
/// How many pages of a channel the log has lines of it asks for.
const PAGES: usize = 10;
/// How many pages of a channel the log has no line of it asks for, and how
/// many such channels it starts in a pass.
const FIRST_PAGES: usize = 1;
const NEW_MOST: usize = 100;
/// Requests that fail one after another before it stops for the connection.
const FAILED_MOST: usize = 3;
/// How many lines of what happened [`status`] keeps.
pub const LINES: usize = 40;

/// Whether the catch-up is waiting, reading or over, and why it ended early.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// It hasn't started: it's off, or there is nothing for it to read.
    #[default]
    Idle,
    /// It started and is waiting to begin.
    Waiting,
    /// It is going through the places it was given.
    Running,
    /// It went through all of them.
    Done,
    /// It ended before that, and why.
    Stopped(String),
}

/// What the catch-up is doing, as the message log's window shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    /// The place it is reading now and the page it asks for.
    pub current: Option<String>,
    /// How many places it was given, how many it compared with the log, how
    /// many it asked Discord for, and how many messages it logged.
    pub listed: usize,
    pub checked: usize,
    pub read: usize,
    pub logged: usize,
    /// What happened, the oldest first: when, in Unix seconds, and what.
    pub lines: Vec<(u64, String)>,
}

static STATUS: Mutex<Status> = Mutex::new(Status {
    state: State::Idle,
    current: None,
    listed: 0,
    checked: 0,
    read: 0,
    logged: 0,
    lines: Vec::new(),
});

/// For each channel a pass asked Discord about, the newest message Discord
/// said it had then, so that the next pass leaves it alone unless something
/// newer came: what it found may not have been logged (a bot's message, with
/// bots off), and would otherwise be asked for again each time.
static ASKED: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

fn asked(channel: &str) -> u64 {
    let asked = ASKED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    asked
        .as_ref()
        .and_then(|asked| asked.get(channel))
        .copied()
        .unwrap_or_default()
}

fn asked_through(channel: &str, last: u64) {
    ASKED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(channel.to_owned(), last);
}

/// What the catch-up is doing now, or did last.
pub fn status() -> Status {
    lock().clone()
}

/// Whether a pass is waiting to begin or reading, so another isn't started
/// over it.
pub(crate) fn active() -> bool {
    matches!(lock().state, State::Waiting | State::Running)
}

fn lock() -> MutexGuard<'static, Status> {
    STATUS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Notes what happened, keeping the last [`LINES`] of it. The same thing
/// again, as a pass that found nothing says after another, is the same line
/// with the time it was last so.
fn note(status: &mut Status, line: impl Into<String>) {
    let line = line.into();
    if let Some(last) = status.lines.last_mut()
        && last.1 == line
    {
        last.0 = now_secs();
        return;
    }
    if status.lines.len() >= LINES {
        status.lines.remove(0);
    }
    status.lines.push((now_secs(), line));
}

/// A channel the log may have missed messages of.
pub(crate) struct Target {
    /// Its server's id and name, none for a DM.
    pub guild: Option<Arc<str>>,
    pub server: Option<Arc<str>>,
    pub channel: String,
    /// Its own name, or for a DM who it is with.
    pub name: String,
    /// Its newest message, as Discord said as the session connected.
    pub last: u64,
}

impl Target {
    /// Where it is, as the status says it.
    fn place(&self) -> String {
        match &self.server {
            Some(server) => format!("{server}, #{}", self.name),
            None => format!("DM with {}", self.name),
        }
    }
}

/// A catch-up going on; it ends with the session that started it.
pub(crate) struct Running(tokio::task::AbortHandle);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
        let mut status = lock();
        if matches!(status.state, State::Waiting | State::Running) {
            status.state = State::Stopped("the session ended".into());
            status.current = None;
            note(&mut status, "Stopped: the session ended.");
        }
    }
}

/// Starts reading `targets` after `wait`, DMs first and then the rest as
/// they're given, unless the log doesn't catch up or has nothing to look at.
/// The counts of the last pass are replaced in [`status`]; the lines of what
/// happened go on after it, unless this is the first, which `wait`s.
pub(crate) fn start(api: Arc<Api>, targets: Vec<Target>, wait: Duration) -> Option<Running> {
    let mut status = lock();
    let kept = if wait.is_zero() {
        std::mem::take(&mut status.lines)
    } else {
        Vec::new()
    };
    *status = Status {
        lines: kept,
        ..Status::default()
    };
    if !msglog::catching_up() {
        note(
            &mut status,
            "Not catching up: the switch is off or the log isn't writing.",
        );
        return None;
    }
    if targets.is_empty() {
        note(
            &mut status,
            "Nothing to read: no DM or channel is chosen under Log only listed, or none has a message.",
        );
        return None;
    }
    status.state = State::Waiting;
    status.listed = targets.len();
    if !wait.is_zero() {
        note(
            &mut status,
            format!(
                "Starting in {} seconds, with {} places listed.",
                wait.as_secs(),
                targets.len()
            ),
        );
    }
    drop(status);
    Some(Running(tokio::spawn(run(api, targets, wait)).abort_handle()))
}

async fn run(api: Arc<Api>, targets: Vec<Target>, wait: Duration) {
    tokio::time::sleep(wait).await;
    {
        let mut status = lock();
        status.state = State::Running;
        if !wait.is_zero() {
            note(&mut status, "Started.");
        }
    }
    let (mut fresh, mut failed) = (0, 0);
    let mut stopped: Option<String> = None;
    for target in targets {
        if !msglog::catching_up() {
            stopped = Some("it was turned off".into());
            break;
        }
        // The rules may have changed since the list was made.
        if !msglog::selected(target.guild.as_deref(), &target.channel) {
            continue;
        }
        if asked(&target.channel) >= target.last {
            lock().checked += 1;
            continue;
        }
        // Reading a log's end is cheap, but not thousands at once.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let channel = target.channel.clone();
        let newest = tokio::task::spawn_blocking(move || msglog::newest(&channel))
            .await
            .ok()
            .flatten();
        lock().checked += 1;
        let pages = match newest {
            // The log has the newest message already.
            Some(newest) if newest >= target.last => {
                // The log only grows: until Discord has a newer message
                // there is nothing to compare.
                asked_through(&target.channel, target.last);
                continue;
            }
            Some(_) => PAGES,
            None if fresh < NEW_MOST => {
                fresh += 1;
                FIRST_PAGES
            }
            None => continue,
        };
        let place = target.place();
        match missed(&api, &target.channel, &place, newest.unwrap_or_default(), pages).await {
            Ok(messages) => {
                failed = 0;
                asked_through(&target.channel, target.last);
                let count = messages.len();
                {
                    let mut status = lock();
                    status.read += 1;
                    status.current = None;
                    status.logged += count;
                    let line = match count {
                        0 => format!("{place}: nothing new."),
                        1 => format!("{place}: logged 1 message."),
                        count => format!("{place}: logged {count} messages."),
                    };
                    note(&mut status, line);
                }
                if count == 0 {
                    continue;
                }
                if let (Some(guild), Some(server)) = (&target.guild, &target.server) {
                    msglog::place(guild, &target.channel, || {
                        Some((server.to_string(), target.name.clone()))
                    });
                }
                msglog::backfill_with_media(
                    &api,
                    target.guild.as_deref(),
                    &target.channel,
                    messages,
                );
            }
            Err(error) => {
                tracing::debug!(%error, channel = %target.channel, "could not read a channel's missed messages");
                failed += 1;
                let limited = error
                    .downcast_ref::<Refused>()
                    .is_some_and(Refused::rate_limited);
                {
                    let mut status = lock();
                    status.current = None;
                    let words: String = error.to_string().chars().take(100).collect();
                    note(&mut status, format!("{place}: could not read it ({words})."));
                }
                if limited {
                    stopped = Some("Discord asked Yapfast to slow down".into());
                    break;
                }
                if failed >= FAILED_MOST {
                    stopped = Some(format!("{FAILED_MOST} requests failed in a row"));
                    break;
                }
            }
        }
    }
    let mut status = lock();
    status.current = None;
    let (checked, read, logged) = (status.checked, status.read, status.logged);
    match stopped {
        Some(why) => {
            note(&mut status, format!("Stopped: {why}."));
            status.state = State::Stopped(why);
        }
        None => {
            status.state = State::Done;
            note(
                &mut status,
                format!(
                    "Done: {checked} places compared, {read} read, {logged} messages logged. \
                     Checks again every {} seconds.",
                    REPEAT.as_secs()
                ),
            );
        }
    }
    drop(status);
    tracing::info!(
        checked,
        read,
        logged,
        "read the messages channels got while Yapfast wasn't there"
    );
}

/// The messages of `channel`, which the status calls `place`, newer than
/// `newest`, newest page first, up to `pages` of them.
async fn missed(
    api: &Api,
    channel: &str,
    place: &str,
    newest: u64,
    pages: usize,
) -> anyhow::Result<Vec<Message>> {
    let mut found = Vec::new();
    let mut before: Option<String> = None;
    for page in 0..pages {
        lock().current = Some(format!("{place}, page {} of up to {pages}", page + 1));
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

    #[test]
    fn a_line_the_same_as_the_last_only_takes_its_time() {
        let mut status = Status::default();
        note(&mut status, "logged 3 messages");
        note(&mut status, "Done: nothing new");
        note(&mut status, "Done: nothing new");
        note(&mut status, "Done: nothing new");
        assert_eq!(status.lines.len(), 2, "what an earlier pass logged stays");
        assert_eq!(status.lines[0].1, "logged 3 messages");
        note(&mut status, "logged 3 messages");
        assert_eq!(status.lines.len(), 3, "only the last line is compared");
    }

    #[test]
    fn a_channel_asked_about_waits_for_a_newer_message() {
        assert_eq!(asked("990001"), 0);
        asked_through("990001", 70);
        assert!(asked("990001") >= 70, "left alone at the same newest message");
        assert!(asked("990001") < 71, "asked again for a newer one");
    }

    #[test]
    fn the_status_keeps_the_last_lines_and_names_where_it_is_reading() {
        let mut status = Status::default();
        for line in 0..LINES + 5 {
            note(&mut status, format!("line {line}"));
        }
        assert_eq!(status.lines.len(), LINES);
        assert_eq!(status.lines[0].1, "line 5", "the oldest went");
        assert_eq!(status.lines[LINES - 1].1, format!("line {}", LINES + 4));
        let channel = Target {
            guild: Some("1".into()),
            server: Some("Guild".into()),
            channel: "2".into(),
            name: "general".into(),
            last: 3,
        };
        assert_eq!(channel.place(), "Guild, #general");
        let dm = Target {
            guild: None,
            server: None,
            channel: "4".into(),
            name: "Ann".into(),
            last: 5,
        };
        assert_eq!(dm.place(), "DM with Ann");
    }
}

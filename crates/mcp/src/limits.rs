//! Every bound the tools enforce, with where its number comes from. A request
//! past one is refused with the limit in the message, never truncated
//! silently.

use std::time::Duration;

/// The largest scenario file a tool reads. Practice scenarios in
/// `bench/tasks` are at most about 70 KB; 4 MiB leaves room for long tapes
/// while keeping a malformed file from filling memory.
pub const SCENARIO_BYTES_MAX: u64 = 4 * 1024 * 1024;

/// The most scenario files a practice set may hold. Tasks ship 6 to 8, and a
/// grade's hidden set is 72 to 144 sessions; 256 covers any practice set
/// without letting a listing walk an arbitrary directory.
pub const SCENARIOS_MAX: usize = 256;

/// The most a session's detail file may inflate to. A 2,000-step session
/// with fills inflates to a few MiB; 64 MiB bounds a reader's memory with
/// a wide margin for multi-market sessions.
pub const DETAIL_BYTES_MAX: u64 = 64 * 1024 * 1024;

/// The most steps one `get_session_steps` page returns. A step is about 200
/// bytes of JSON, so a full page stays near 40 KB of a model's context.
pub const STEPS_PER_PAGE_MAX: u32 = 200;

/// The page size when the caller names none: enough to see a move develop,
/// small enough to page through a session cheaply.
pub const STEPS_PER_PAGE_DEFAULT: u32 = 50;

/// The longest a scenario or task name may be. Names are file stems in a
/// task directory; 128 bytes is far past any task's and refuses junk early.
pub const NAME_BYTES_MAX: usize = 128;

/// How long an interview form may wait for the author. A form is a few short
/// fields; ten minutes covers thinking time without holding a tool call
/// open forever when nobody is there.
pub const ELICITATION_TIMEOUT: Duration = Duration::from_secs(600);

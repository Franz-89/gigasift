//! What goes in and comes out. Text for the user is written by the interface.

use unhoard_core::tree::NodeId;

/// What is known about the system the tree was read from.
#[derive(Clone, Copy, Debug)]
pub struct Facts<'a> {
    /// Unix seconds.
    pub now: i64,
    pub thresholds: Thresholds,
    /// A cloud service shown as a disk.
    pub cloud_drive: bool,
    pub places: &'a [Place],
    /// Executable names; `None` if unknown.
    pub running: Option<&'a [&'a str]>,
    pub ignored: &'a [NodeId],
    pub answers: &'a [Answer],
    /// Folders the scan could not read completely. Nothing that is or holds one
    /// is proposed by a rule that depends on the age of the content.
    pub unreadable: &'a [NodeId],
}

/// Ages in days.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Thresholds {
    /// Temporary files older than this are safe to delete.
    pub temp_safe_days: u32,
    /// Temporary files at least this old are worth a look.
    pub temp_review_days: u32,
    /// Crash dumps and error reports are kept at least this long.
    pub report_days: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            temp_safe_days: 7,
            temp_review_days: 1,
            report_days: 30,
        }
    }
}

/// A folder with a known role.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Place {
    pub node: NodeId,
    pub kind: PlaceKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PlaceKind {
    Temp,
    Downloads,
    Desktop,
    Personal,
    Profile,
    LocalData,
    RoamingData,
    SharedData,
    Windows,
    Programs,
    OtherProfile,
    Synced,
    RecycleBin,
}

/// What only the disk can tell. The caller answers and calls
/// [`suggest`](crate::suggest) again; without an answer the rule stays silent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Question {
    /// Whether the file, or anything in the folder, is open. A yes also rules
    /// out every folder that holds it.
    InUse(NodeId),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    InUse(NodeId, bool),
}

#[derive(Default, PartialEq, Eq, Debug)]
pub struct Outcome {
    pub suggestions: Vec<Suggestion>,
    pub questions: Vec<Question>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Suggestion {
    pub rule: RuleId,
    pub level: Level,
    pub action: Action,
    pub nodes: Vec<NodeId>,
    /// Allocated bytes freed, not counted by an earlier suggestion.
    pub bytes: u64,
    pub evidence: Evidence,
    /// Deleting also deletes from a cloud service.
    pub synced: bool,
}

/// In the order suggestions are listed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum RuleId {
    TempFiles,
    BrowserCache,
    Thumbnails,
    GraphicsCache,
    CrashReports,
    AppCache,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    /// Selected in advance.
    Safe,
    Review,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Delete,
}

/// The facts a reason is written from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Evidence {
    /// The application that owns the nodes.
    pub app: Option<&'static str>,
    /// Days since the latest change in any node; `None` if not known for all.
    pub days_still: Option<u64>,
}

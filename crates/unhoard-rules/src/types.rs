//! What goes in and comes out. Text for the user is written by the interface.

use unhoard_core::tree::NodeId;

/// What is known about the system the tree was read from.
///
/// Every id and answer belongs to the tree as it is now. After
/// [`Tree::apply`](unhoard_core::tree::Tree::apply) an id may name another
/// entry, so all of them must be collected again.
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
    /// The tree starts at the root of a volume. If not, a repository may lie
    /// above it, out of sight.
    pub whole_volume: bool,
}

/// Ages in days, sizes in allocated bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Thresholds {
    /// Temporary files older than this are safe to delete.
    pub temp_safe_days: u32,
    /// Temporary files at least this old are worth a look.
    pub temp_review_days: u32,
    /// Crash dumps and error reports are kept at least this long.
    pub report_days: u32,
    /// Downloaded installers older than this are worth a look.
    pub installer_days: u32,
    /// Other downloads must be still at least this long and this large.
    pub old_download_days: u32,
    pub old_download_bytes: u64,
    /// A large file is this large and still for longer than this.
    pub large_file_bytes: u64,
    pub large_file_days: u32,
    /// Smaller virtual disks are not mentioned.
    pub virtual_disk_bytes: u64,
    /// A project still for longer than this is no longer being worked on.
    pub project_still_days: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            temp_safe_days: 7,
            temp_review_days: 1,
            report_days: 30,
            installer_days: 30,
            old_download_days: 180,
            old_download_bytes: 50 << 20,
            large_file_bytes: 1 << 30,
            large_file_days: 365,
            virtual_disk_bytes: 1 << 30,
            project_still_days: 30,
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
    /// Whether Git tracks anything in the folder.
    Versioned(NodeId),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    InUse(NodeId, bool),
    Versioned(NodeId, bool),
}

/// The bytes of [`Level::Info`] suggestions are not space that can be freed
/// here: never add them to the others.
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
    /// No node is below another one, here or in another suggestion. In the order
    /// of the tree; [`RuleId::LargeFiles`] has the largest first.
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
    Installers,
    OldDownloads,
    PhoneBackup,
    RecycleBin,
    /// Made again by a developer's tools; the evidence names which.
    Regenerable,
    /// Downloaded again by a package manager.
    PackageCache,
    LargeFiles,
    /// Page and swap files.
    VirtualMemory,
    Hibernation,
    PreviousWindows,
    /// The component store, `WinSxS`.
    WindowsComponents,
    WindowsUpdates,
    /// The application is in the evidence when the path tells it.
    VirtualDisk,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    /// Selected in advance.
    Safe,
    Review,
    /// Explained only: nothing to delete here.
    Info,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Delete,
    /// Empty it through the system; the folder stays. It cannot be undone.
    EmptyRecycleBin,
    /// The user decides what to do with each node.
    Choose,
    /// Say which tool of the system frees this space.
    Explain,
}

/// The facts a reason is written from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Evidence {
    /// The application that owns the nodes, or the kind of project.
    pub app: Option<&'static str>,
    /// Days since the latest change in any node; `None` if not known for all.
    /// For [`RuleId::Regenerable`], since the latest change in the projects.
    pub days_still: Option<u64>,
}

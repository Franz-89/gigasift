//! What goes in and comes out. Text for the user is written by the interface.

use gigasift_core::tree::NodeId;

/// What is known about the system the tree was read from.
///
/// Every id and answer belongs to the tree as it is now. After
/// [`Tree::apply`](gigasift_core::tree::Tree::apply) an id may name another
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
    /// Nodes that whoever acts on a suggestion would refuse to remove: no rule proposes to
    /// remove or zip one of them. What is inside or around one is judged on its own.
    pub kept: &'a [NodeId],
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
    /// A folder is worth zipping when still for longer than this, this large,
    /// and shrinking by at least this share.
    pub still_folder_days: u32,
    pub still_folder_bytes: u64,
    pub zip_saving_percent: u32,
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
            still_folder_days: 365,
            still_folder_bytes: 100 << 20,
            zip_saving_percent: 30,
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
/// [`suggest`](crate::suggest) again; without an answer the rule stays silent. A caller that
/// gave up on [`InUse`](Question::InUse) for lack of time or effort says
/// [`InUseUnknown`](Answer::InUseUnknown) instead.
///
/// A rule that needs another reading of the disk, such as how far a program
/// would shrink if compressed in place, adds its variant here and in
/// [`Answer`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Question {
    /// Whether the file, or anything in the folder, is open. A yes also rules
    /// out every folder that holds it.
    InUse(NodeId),
    /// Whether Git tracks anything in the folder.
    Versioned(NodeId),
    /// How large an archive of the folder would be, without the folders in
    /// `without`. At most 200 are open at a time, the largest folders.
    ZipSaving {
        folder: NodeId,
        without: Vec<NodeId>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    InUse(NodeId, bool),
    /// Whether it is open was not found out, being more than the caller looks
    /// through or has time for. What is proposed of it is to be reviewed, and
    /// says that it was not checked. Not for what cannot be checked at all:
    /// that gets no answer.
    InUseUnknown(NodeId),
    Versioned(NodeId, bool),
    /// The expected size of the archive asked about. To be given again only
    /// while the question's `without` stays the same.
    ZipSaving {
        folder: NodeId,
        archive_bytes: u64,
    },
    /// No archive can be made of the folder, whatever it would save.
    ZipRefused(NodeId),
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
    /// Allocated bytes freed, not counted by another suggestion. For a zip,
    /// what the archive saves.
    pub bytes: u64,
    /// Folders inside the nodes that must be removed first; [`bytes`](Self::bytes)
    /// does not include them, their own suggestions do. Empty but for a zip.
    pub after: Vec<NodeId>,
    pub evidence: Evidence,
    /// Deleting also deletes from a cloud service.
    pub synced: bool,
}

/// In the order suggestions are listed.
///
/// A new rule adds its variant where it should be listed and its entry in the
/// rule table, whose order says which rule gets space two of them want. Rules on
/// installed programs take their list from [`Facts`].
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
    /// Zip what has not changed in a year.
    StillFolders,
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

/// What the caller does with the nodes. A rule that asks for something else,
/// such as uninstalling a program or compressing it where it is, adds it here.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Delete,
    /// Put each node in an archive and remove it, after [`Suggestion::after`].
    Zip,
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
    /// Nobody could tell whether a program is using the nodes. Never so for
    /// what is [`Level::Safe`].
    pub use_unchecked: bool,
}

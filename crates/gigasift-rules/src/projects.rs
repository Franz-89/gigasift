//! Folders a developer's tools make again. A name alone proves nothing: each
//! counts only beside the file of the project that rebuilds it.

use std::collections::HashSet;

use gigasift_core::record::Flags;
use gigasift_core::tree::{NodeId, Tree};

use crate::engine::{Group, Run};
use crate::pattern::matches;
use crate::types::{Action, Level, RuleId};

/// Where the project file is.
#[derive(Clone, Copy)]
enum Project {
    Beside,
    /// Beside, or in any folder above.
    Above,
}

/// What shows the folder was made by the tool.
#[derive(Clone, Copy)]
enum Proof {
    Name,
    Holds(&'static str),
    OnlyFiles(&'static str),
    /// Only configuration folders, next to a proven `obj`.
    DotNetOutput,
}

/// What pins the versions a rebuild needs.
#[derive(Clone, Copy)]
enum Lock {
    Beside(&'static str),
    NotNeeded,
    /// The tool has none.
    Never,
}

#[derive(Clone, Copy)]
struct Kind {
    app: &'static str,
    folder: &'static str,
    project: &'static str,
    place: Project,
    proof: Proof,
    lock: Lock,
    /// Installed programs ship folders of this kind that nothing rebuilds.
    shipped: bool,
    /// The user's own data is often found inside, such as a development
    /// database: it is never removed as a step towards something else.
    holds_data: bool,
}

const fn kind(
    app: &'static str,
    folder: &'static str,
    project: &'static str,
    proof: Proof,
    lock: Lock,
) -> Kind {
    Kind {
        app,
        folder,
        project,
        place: Project::Beside,
        proof,
        lock,
        shipped: false,
        holds_data: false,
    }
}

const NODE_LOCK: Lock = Lock::Beside(
    "package-lock.json|npm-shrinkwrap.json|yarn.lock|pnpm-lock.yaml|bun.lock|bun.lockb",
);
const DOTNET: &str = "*.csproj|*.fsproj|*.vbproj";
const DOTNET_OBJ: &str = "project.assets.json|*.nuget.g.props";
const DOTNET_LOCK: Lock = Lock::Beside("packages.lock.json");
const GRADLE_LOCK: Lock = Lock::Beside("gradle.lockfile");
const PYTHON: &str = "requirements*.txt|pyproject.toml|Pipfile|setup.py";

const KINDS: &[Kind] = &[
    kind(
        "Rust",
        "target",
        "Cargo.toml",
        Proof::Holds("CACHEDIR.TAG|.rustc_info.json"),
        Lock::Beside("Cargo.lock"),
    ),
    Kind {
        shipped: true,
        ..kind(
            "Node",
            "node_modules",
            "package.json",
            Proof::Name,
            NODE_LOCK,
        )
    },
    // Not `dist`, `build` or `out`: they may be made by hand or be the only copy.
    Kind {
        shipped: true,
        ..kind(
            "Node",
            ".next|.nuxt|.svelte-kit",
            "package.json",
            Proof::Name,
            NODE_LOCK,
        )
    },
    kind(
        "Node",
        ".turbo|.parcel-cache",
        "package.json",
        Proof::Name,
        NODE_LOCK,
    ),
    kind(".NET", "obj", DOTNET, Proof::Holds(DOTNET_OBJ), DOTNET_LOCK),
    // Never certain: development databases are often kept in `bin\Debug`.
    Kind {
        holds_data: true,
        ..kind(".NET", "bin", DOTNET, Proof::DotNetOutput, Lock::Never)
    },
    // Compiling again downloads the dependencies, and Maven cannot pin them all:
    // never certain that the same output comes back. Embedded databases are
    // often created there.
    Kind {
        holds_data: true,
        ..kind(
            "Java",
            "target",
            "pom.xml",
            Proof::Holds("classes|maven-status"),
            Lock::Never,
        )
    },
    kind(
        "Java",
        "build",
        "build.gradle|build.gradle.kts",
        Proof::Holds("classes|libs|tmp"),
        GRADLE_LOCK,
    ),
    kind(
        "Java",
        ".gradle",
        "settings.gradle*|build.gradle*",
        Proof::Name,
        GRADLE_LOCK,
    ),
    kind(
        "Python",
        ".venv|venv|env",
        PYTHON,
        Proof::Holds("pyvenv.cfg"),
        Lock::Beside("poetry.lock|uv.lock|Pipfile.lock|pdm.lock"),
    ),
    Kind {
        place: Project::Above,
        ..kind(
            "Python",
            "__pycache__",
            PYTHON,
            Proof::OnlyFiles("*.pyc"),
            Lock::NotNeeded,
        )
    },
    Kind {
        place: Project::Above,
        ..kind(
            "Python",
            ".pytest_cache|.mypy_cache|.ruff_cache",
            PYTHON,
            Proof::Name,
            Lock::NotNeeded,
        )
    },
    // Its environments are installed anew, at whatever versions are then found.
    Kind {
        place: Project::Above,
        ..kind("Python", ".tox", PYTHON, Proof::Name, Lock::Never)
    },
];

/// For each kind looked for from above, the outermost project folder, as a
/// position in the walk.
type Roots = [Option<usize>; KINDS.len()];

struct Folder {
    parent: usize,
    /// Latest change of the files that are the project's own.
    newest: i64,
    /// Whether something there has no known date or was not read.
    unproven: bool,
}

struct Found {
    node: NodeId,
    kind: &'static Kind,
    project: usize,
    locked: bool,
    under_git: bool,
}

#[derive(Default)]
struct Walk {
    folders: Vec<Folder>,
    found: Vec<Found>,
    git: Vec<NodeId>,
}

/// What tools keep inside projects: every regenerable folder, whatever its age
/// or place, and every `.git` folder. Looking there for the user's duplicates
/// makes no sense.
pub fn project_internals(tree: &Tree) -> Vec<NodeId> {
    let walk = walk(tree, &HashSet::new());
    let mut nodes: Vec<NodeId> = walk.found.iter().map(|f| f.node).collect();
    nodes.extend(walk.git);
    nodes.sort_unstable_by_key(|n| n.0);
    nodes
}

/// Visits the folders that are not internals themselves, parents first.
fn walk(tree: &Tree, unreadable: &HashSet<NodeId>) -> Walk {
    let mut walk = Walk::default();
    let mut stack = vec![(tree.root(), 0, [None; KINDS.len()], false)];
    while let Some((node, parent, mut roots, mut under_git)) = stack.pop() {
        let at = walk.folders.len();
        let mut folder = Folder {
            parent,
            newest: tree.own(node).modified,
            unproven: tree.own(node).modified == i64::MIN || unreadable.contains(&node),
        };
        for (root, kind) in roots.iter_mut().zip(KINDS) {
            let above = matches!(kind.place, Project::Above);
            if above && root.is_none() && holds_file(tree, node, kind.project) {
                *root = Some(at);
            }
        }
        under_git |= tree.children(node).any(|c| is_git(tree, c));
        for child in tree.children(node) {
            let flags = tree.flags(child);
            if !flags.contains(Flags::DIRECTORY) {
                let modified = tree.own(child).modified;
                if !is_git(tree, child) {
                    folder.newest = folder.newest.max(modified);
                    folder.unproven |= modified == i64::MIN;
                }
            } else if flags.contains(Flags::LINK) || flags.contains(Flags::SYNTHETIC) {
                continue;
            } else if is_git(tree, child) {
                walk.git.push(child);
            } else if let Some((index, kind)) = recognise(tree, unreadable, node, child, &roots) {
                walk.found.push(Found {
                    node: child,
                    kind,
                    project: roots[index].unwrap_or(at),
                    locked: match kind.lock {
                        Lock::Beside(lock) => holds_file(tree, node, lock),
                        Lock::NotNeeded => true,
                        Lock::Never => false,
                    },
                    under_git,
                });
            } else {
                stack.push((child, at, roots, under_git));
            }
        }
        walk.folders.push(folder);
    }
    // Every folder comes after its parent.
    for at in (1..walk.folders.len()).rev() {
        let Folder {
            parent,
            newest,
            unproven,
            ..
        } = walk.folders[at];
        let above = &mut walk.folders[parent];
        above.newest = above.newest.max(newest);
        above.unproven |= unproven;
    }
    walk
}

fn is_git(tree: &Tree, node: NodeId) -> bool {
    tree.name(node).eq_ignore_ascii_case(b".git")
}

fn holds_file(tree: &Tree, folder: NodeId, pattern: &str) -> bool {
    tree.children(folder)
        .any(|c| !tree.flags(c).contains(Flags::DIRECTORY) && matches(pattern, tree.name(c)))
}

fn holds(tree: &Tree, folder: NodeId, pattern: &str) -> bool {
    tree.children(folder)
        .any(|c| matches(pattern, tree.name(c)))
}

fn recognise(
    tree: &Tree,
    unreadable: &HashSet<NodeId>,
    parent: NodeId,
    folder: NodeId,
    roots: &Roots,
) -> Option<(usize, &'static Kind)> {
    KINDS.iter().enumerate().find(|&(index, kind)| {
        matches(kind.folder, tree.name(folder))
            && match kind.place {
                Project::Beside => holds_file(tree, parent, kind.project),
                Project::Above => roots[index].is_some(),
            }
            && match kind.proof {
                Proof::Name => true,
                Proof::Holds(pattern) => holds(tree, folder, pattern),
                // Said of everything inside, so all of it must have been read.
                Proof::OnlyFiles(pattern) => {
                    !unreadable.contains(&folder) && only_files(tree, folder, pattern)
                }
                Proof::DotNetOutput => {
                    !unreadable.contains(&folder)
                        && only_configurations(tree, folder)
                        && tree
                            .children(parent)
                            .any(|c| matches("obj", tree.name(c)) && holds(tree, c, DOTNET_OBJ))
                }
            }
    })
}

fn only_files(tree: &Tree, folder: NodeId, pattern: &str) -> bool {
    let mut children = tree.children(folder).peekable();
    children.peek().is_some()
        && children
            .all(|c| !tree.flags(c).contains(Flags::DIRECTORY) && matches(pattern, tree.name(c)))
}

fn only_configurations(tree: &Tree, folder: NodeId) -> bool {
    const CONFIGURATIONS: &str = "Debug|Release|x64|x86|ARM|ARM64|AnyCPU|Any CPU";
    let mut children = tree.children(folder).peekable();
    children.peek().is_some()
        && children.all(|c| {
            tree.flags(c).contains(Flags::DIRECTORY) && matches(CONFIGURATIONS, tree.name(c))
        })
}

pub(crate) fn regenerable(run: &mut Run<'_>) {
    let unreadable: HashSet<NodeId> = run.facts.unreadable.iter().copied().collect();
    let walk = walk(run.tree, &unreadable);
    let days = run.facts.thresholds.project_still_days;
    run.regenerable = walk
        .found
        .iter()
        .map(|f| (f.node, f.kind.holds_data))
        .collect();
    for found in &walk.found {
        let node = found.node;
        if !run.may_be_a_project(node, found.kind.shipped) {
            continue;
        }
        // A repository inside may hold work that exists nowhere else.
        if run.holds_git(node) {
            continue;
        }
        let Some(candidate) = run.any_zone(node) else {
            continue;
        };
        if !run.unversioned(node, found.under_git) {
            continue;
        }
        let project = &walk.folders[found.project];
        let still = run
            .still_since(project.newest)
            .filter(|_| !project.unproven);
        let proven = still.is_some_and(|age| age > run.seconds(days));
        let level = if found.locked && proven && !run.partly_unread(node) {
            Level::Safe
        } else {
            Level::Review
        };
        let mut group = Group::new(RuleId::Regenerable, level, Action::Delete);
        group.app = Some(found.kind.app);
        run.propose_still(group, candidate, still);
    }
}

//! Windows services for shared removal reviews and actions.

use std::io;
use std::path::{Path, PathBuf};

use gigasift_actions::{FinalPlan, Guard, Irrevocable, Outcome, Plan};
use gigasift_app::removal::{LostCopies, NoArchive, Released, RemovalConsent, RemovalEngine};
use gigasift_app::text::{Locale, TextKey, archive_problem, failure_reason, text};
use gigasift_archive::Error;
use gigasift_core::scan::{Progress, ScanOutcome};
use gigasift_core::tree::{NodeId, Tree};

use gigasift_dupes::{Group, Mismatch, VerifyError};

use crate::act::{
    Altered, NotBegun, Operated, Receipt, SecondReview, WinPlatform, Withheld, delete_for_good,
    disk_path, estimate_zip_at, free, left_without_copy, no_archive, operate, unopenable_in,
};
use crate::volume::volume_of;

pub struct WindowsActions;

impl WindowsActions {
    pub fn platform(root: &Path, scan: &ScanOutcome) -> io::Result<WinPlatform> {
        WinPlatform::new(root, &scan.tree, scan.meta.volume_id, scan.method)
    }
}

impl RemovalEngine for WindowsActions {
    type Platform = WinPlatform;
    type Receipt = Receipt;
    type Operated = Operated<Receipt>;
    type Second<'t> = SecondReview<'t>;

    fn unopenable(&self, tree: &Tree, node: NodeId) -> Option<String> {
        unopenable_in(tree, node)
    }

    fn disk_path(&self, tree: &Tree, node: NodeId) -> PathBuf {
        disk_path(&tree.path(node))
    }

    fn zip_name_key(&self, name: &[u8]) -> String {
        String::from_utf8_lossy(name).to_lowercase()
    }

    fn zip_exists(&self, destination: &Path) -> bool {
        destination.symlink_metadata().is_ok()
    }

    fn no_archive(&self, folder: &Path) -> Option<NoArchive> {
        // What cannot be looked at fails where it is read, which tells why.
        no_archive(folder).ok().flatten()
    }

    fn zip_volume(&self, folder: &Path) -> Option<(String, u64)> {
        let volume = volume_of(folder).ok()?;
        Some((volume.root, volume.free))
    }

    fn estimate(&self, folder: &Path, progress: &Progress) -> Result<u64, Error> {
        Ok(estimate_zip_at(folder, progress)?.archive_bytes)
    }

    fn left_without_copy_by(
        &self,
        platform: &WinPlatform,
        plan: &Plan<'_>,
        groups: &[Group],
    ) -> io::Result<Vec<usize>> {
        left_without_copy(platform, plan, groups)
    }

    fn finds_again(&self, platform: &WinPlatform) -> bool {
        platform.finds_again_in_bin()
    }

    fn has_bin(&self, platform: &WinPlatform) -> bool {
        platform.has_bin()
    }

    fn archive(&self, operated: &Operated<Receipt>, item: &[&[u8]]) -> Option<PathBuf> {
        operated.archive(item)
    }

    fn temporary_zip<'o>(
        &self,
        operated: &'o Operated<Receipt>,
        item: usize,
    ) -> Option<&'o [Vec<u8>]> {
        operated.temporary_zips.get(&item).map(Vec::as_slice)
    }

    fn journal_finish_error<'o>(&self, operated: &'o Operated<Receipt>) -> Option<&'o io::Error> {
        operated.journal_finish_error.as_ref()
    }

    fn explain_refusal(
        &self,
        locale: Locale,
        error: &(dyn std::error::Error + 'static),
    ) -> Option<String> {
        error
            .downcast_ref::<Withheld>()
            .map(|why| withheld(locale, why))
    }

    fn explain_start_error(&self, locale: Locale, error: &io::Error) -> (String, bool) {
        let say = |it, en| words(locale, it, en);
        let (message, path) = match NotBegun::of(error) {
            Some(NotBegun::Log(error)) => {
                let mut message = match error.kind() {
                    io::ErrorKind::WouldBlock => say(
                        "Un’altra operazione sta usando il registro.",
                        "Another operation is using the journal.",
                    ),
                    _ => say(
                        "Impossibile scrivere nel registro delle operazioni.",
                        "Could not write to the operation journal.",
                    ),
                }
                .to_owned();
                if let Some(code) = error.raw_os_error() {
                    message.push_str(&format!(" ({} {code})", say("Codice", "Code")));
                }
                return (message, true);
            }
            Some(NotBegun::OtherScan | NotBegun::OtherDisk) => (
                say(
                    "La scansione o l’origine è cambiata. Rivedi la selezione.",
                    "The scan or source changed. Review the selection again.",
                ),
                None,
            ),
            Some(NotBegun::OtherSearch) => (
                say(
                    "La ricerca dei duplicati va ripetuta.",
                    "The duplicate search must be run again.",
                ),
                None,
            ),
            Some(NotBegun::Protected { path, .. }) => (
                say(
                    "Un elemento ora è protetto. Rivedi la selezione.",
                    "An item is now protected. Review the selection again.",
                ),
                Some(path),
            ),
            Some(NotBegun::Warned { path, warning, .. }) => (
                match warning {
                    gigasift_actions::Warning::InSynced(_) => say(
                        "Un elemento ora si trova in una cartella sincronizzata.",
                        "An item is now in a synced folder.",
                    ),
                    gigasift_actions::Warning::HoldsSynced(_) => say(
                        "Un elemento ora contiene una cartella sincronizzata.",
                        "An item now contains a synced folder.",
                    ),
                },
                Some(path),
            ),
            None => {
                return (
                    text(
                        locale,
                        TextKey::ReviewError(gigasift_app::removal::RemovalError::Failed),
                    ),
                    false,
                );
            }
        };
        (
            path.map_or_else(
                || message.into(),
                |path| format!("{message} {}", shown_path(path)),
            ),
            false,
        )
    }

    fn operate(
        &self,
        platform: &WinPlatform,
        plan: &Plan<'_>,
        kept_copies: &[Group],
        _consent: RemovalConsent,
        progress: &Progress,
    ) -> io::Result<Operated<Receipt>> {
        operate(platform, plan, kept_copies, progress)
    }

    fn outcome<'o>(&self, operated: &'o Operated<Receipt>) -> &'o Outcome<Receipt> {
        operated.outcome()
    }

    fn free(
        &self,
        platform: &WinPlatform,
        operated: Operated<Receipt>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> Released<Operated<Receipt>> {
        free(platform, operated, consent, progress)
    }

    fn review_again<'t>(
        &self,
        operated: &Operated<Receipt>,
        guard: &Guard<'t>,
        platform: &WinPlatform,
        chosen: &[usize],
        progress: &Progress,
    ) -> io::Result<SecondReview<'t>> {
        operated.review_again(guard, platform, chosen, progress)
    }

    fn plan<'s, 't>(&self, second: &'s Self::Second<'t>) -> &'s FinalPlan<'t> {
        second.plan()
    }

    fn left_without_copy(&self, second: &SecondReview<'_>) -> Vec<LostCopies> {
        second.left_without_copy()
    }

    fn delete_for_good(
        &self,
        platform: &WinPlatform,
        second: SecondReview<'_>,
        consent: Irrevocable,
        progress: &Progress,
    ) -> io::Result<Outcome<Receipt>> {
        delete_for_good(platform, second, consent, progress)
    }
}

fn words<'a>(locale: Locale, it: &'a str, en: &'a str) -> &'a str {
    match locale {
        Locale::It => it,
        Locale::En => en,
    }
}

fn shown_path(path: &Path) -> String {
    gigasift_app::display::display_name(path.as_os_str().as_encoded_bytes())
}

fn mismatch(locale: Locale, why: &Mismatch) -> &str {
    let (it, en) = match why {
        Mismatch::Changed => ("Il contenuto è cambiato.", "The contents changed."),
        Mismatch::Missing => ("L’elemento non si trova più.", "The item is missing."),
        Mismatch::Io(_) => (
            "Impossibile leggere l’elemento.",
            "The item could not be read.",
        ),
        Mismatch::ExtraData => (
            "L’elemento contiene dati non verificati.",
            "The item contains data that was not verified.",
        ),
        Mismatch::Listing => (
            "I nomi nella cartella sono cambiati.",
            "The names in the folder changed.",
        ),
    };
    words(locale, it, en)
}

fn withheld(locale: Locale, why: &Withheld) -> String {
    let say = |it, en| words(locale, it, en);
    match why {
        Withheld::NoCopyStays => say(
            "Non rimarrebbe nessun’altra copia.",
            "No other copy would remain.",
        )
        .into(),
        Withheld::CopyGone => say(
            "La copia da conservare è cambiata o non si trova più. Ripeti la revisione.",
            "The copy to keep changed or is missing. Review again.",
        )
        .into(),
        Withheld::CopyUnread { path, why } => {
            let reason = match why {
                Altered::Missing => say(
                    "La copia da conservare non si trova più.",
                    "The copy to keep is missing.",
                ),
                Altered::Changed => say(
                    "La copia da conservare è cambiata.",
                    "The copy to keep changed.",
                ),
                Altered::InUse => say(
                    "La copia da conservare è in uso.",
                    "The copy to keep is in use.",
                ),
                Altered::Untellable => say(
                    "Il disco non permette di verificare la copia da conservare.",
                    "The drive does not let us verify the copy to keep.",
                ),
                Altered::Unreadable(_) => say(
                    "Impossibile leggere la copia da conservare.",
                    "The copy to keep could not be read.",
                ),
            };
            format!("{reason} {}", shown_path(path))
        }
        Withheld::Copy(why) => mismatch(locale, why).into(),
        Withheld::Kept(why) => format!(
            "{} {}",
            say(
                "Verifica della copia da conservare non riuscita.",
                "Verification of the copy to keep failed."
            ),
            mismatch(locale, why),
        ),
        Withheld::Group(why) => match why {
            VerifyError::Cancelled => say(
                "Verifica dei duplicati annullata.",
                "Duplicate verification was cancelled.",
            )
            .into(),
            VerifyError::Keep(why) => mismatch(locale, why).into(),
            VerifyError::KeepNotMember
            | VerifyError::NothingDoomed
            | VerifyError::Repeated(_)
            | VerifyError::KeepDoomed
            | VerifyError::NotMember(_)
            | VerifyError::Nested(_) => say(
                "La scelta delle copie non corrisponde al gruppo di duplicati.",
                "The chosen copies do not match the duplicate group.",
            )
            .into(),
        },
        Withheld::Folder(why) => format!(
            "{} {}",
            say(
                "Impossibile aprire la cartella.",
                "The folder could not be opened."
            ),
            failure_reason(locale, why)
        ),
        Withheld::Unverifiable(_) => say(
            "Il disco non permette di escludere modifiche durante la creazione dello zip.",
            "This drive does not let us rule out changes while creating the zip.",
        )
        .into(),
        Withheld::Zip(error) => archive_problem(locale, &(&error.kind).into()),
        Withheld::Panicked(_) => say(
            "Un errore ha interrotto il controllo.",
            "An error stopped the check.",
        )
        .into(),
        Withheld::NotHeld(_) => say(
            "Impossibile proteggere lo zip da modifiche durante lo spostamento.",
            "The zip could not be protected from changes during the move.",
        )
        .into(),
        Withheld::Partial { why, .. } | Withheld::ArchiveStays { why, .. } => withheld(locale, why),
    }
}

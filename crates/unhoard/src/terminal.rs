//! The person at the terminal: questions, progress and Ctrl+C.

use std::io::{self, IsTerminal, Write};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Once, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use unhoard_core::scan::Progress;
use windows_sys::Win32::Foundation::{ERROR_OPERATION_ABORTED, GetLastError, HANDLE, SetLastError};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_LINE_INPUT, FlushConsoleInputBuffer, GetConsoleMode,
    GetNumberOfConsoleInputEvents, GetStdHandle, INPUT_RECORD, KEY_EVENT, PeekConsoleInputW,
    ReadConsoleW, STD_INPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::core::BOOL;

use crate::show::size;

/// The person who answers.
#[allow(dead_code, reason = "for the commands that ask, which come next")]
pub trait Talk {
    /// The line typed in answer to `question`, without its end; `None` for anything that is
    /// not exactly that.
    fn ask(&mut self, question: &str) -> Option<String>;
    fn is_interactive(&self) -> bool;
}

/// Where answers are typed.
#[allow(dead_code, reason = "for the commands that ask, which come next")]
pub trait Input {
    /// Drops what was typed or pasted and not read yet.
    fn forget(&mut self) -> io::Result<()>;
    /// What arrives next, in UTF-16 and cut anywhere; empty if nothing more can be read.
    /// [`io::ErrorKind::Interrupted`] if Ctrl+C ended the read.
    fn read(&mut self) -> io::Result<Vec<u16>>;
    /// Whether something was typed beyond what has been read.
    fn more_waiting(&mut self) -> bool;
}

/// The Ctrl+C presses, and what they are to cancel. They are only taken from Windows, which
/// would end the program, while something is at stake: a progress in use or a question.
#[derive(Default)]
pub struct Interrupts {
    presses: AtomicUsize,
    /// The questions that wait for their answer.
    asking: AtomicUsize,
    watched: Mutex<Vec<Weak<Progress>>>,
}

impl Interrupts {
    /// A progress that every press cancels, cancelled already if one was taken before.
    pub fn progress(&self) -> Arc<Progress> {
        let progress = Arc::new(Progress::default());
        // Held while looking at the presses, so that none falls between the two.
        let mut watched = lock(&self.watched);
        watched.retain(|work| work.strong_count() > 0);
        watched.push(Arc::downgrade(&progress));
        if self.presses() > 0 {
            progress.cancel();
        }
        progress
    }

    /// Takes a press if something is at stake, and says whether it did.
    pub fn pressed(&self) -> bool {
        let watched = lock(&self.watched);
        let work: Vec<_> = watched.iter().filter_map(Weak::upgrade).collect();
        if work.is_empty() && self.asking.load(Ordering::SeqCst) == 0 {
            return false;
        }
        self.presses.fetch_add(1, Ordering::SeqCst);
        for work in work {
            work.cancel();
        }
        true
    }

    fn presses(&self) -> usize {
        self.presses.load(Ordering::SeqCst)
    }

    /// Puts a question at stake until what is returned is dropped.
    fn question(&self) -> Asking<'_> {
        self.asking.fetch_add(1, Ordering::SeqCst);
        Asking(self)
    }

    /// Waits for the press that ended a read, which is told on a thread of its own, so that
    /// it does not come when the question is no longer at stake. `before` is the count of the
    /// presses when the read returned: an earlier one did not end it.
    fn await_press(&self, before: usize) {
        for _ in 0..100 {
            if self.presses() > before {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

struct Asking<'a>(&'a Interrupts);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.asking.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The longest answer, in UTF-16 units: 32 KiB, far more than any answer.
const LONGEST_LINE: usize = 16 * 1024;

/// The questions of a command, on standard error so that they stay out of the result.
pub struct Terminal<'a, I, W> {
    pub input: I,
    pub output: W,
    pub interactive: bool,
    pub interrupts: &'a Interrupts,
}

impl<I: Input, W: Write> Talk for Terminal<'_, I, W> {
    fn ask(&mut self, question: &str) -> Option<String> {
        if !self.interactive {
            return None;
        }
        // Before the question is shown: what was typed until now answers something else.
        self.input.forget().ok()?;
        let _asking = self.interrupts.question();
        // Whoever has pressed Ctrl+C has said no to all that comes after.
        let pressed = || self.interrupts.presses() > 0;
        if pressed() {
            return None;
        }
        writeln!(self.output, "{question}")
            .and_then(|()| self.output.flush())
            .ok()?;
        if pressed() {
            return None;
        }
        let answer = self.line().filter(|_| self.interrupts.presses() == 0);
        if answer.is_none() {
            // Or the rest of a paste would be left for the shell to run.
            _ = self.input.forget();
        }
        answer
    }

    fn is_interactive(&self) -> bool {
        self.interactive
    }
}

impl<I: Input, W: Write> Terminal<'_, I, W> {
    /// The one line that was typed, if that is what arrived.
    fn line(&mut self) -> Option<String> {
        const END_OF_LINE: u16 = 0x0a;
        const RETURN: u16 = 0x0d;
        /// What Ctrl+Z, the end of input of a console, puts in the line.
        const END_OF_INPUT: u16 = 0x1a;

        let mut typed = Vec::new();
        let mut too_long = false;
        loop {
            let piece = match self.input.read() {
                Ok(piece) => piece,
                Err(error) => {
                    if error.kind() == io::ErrorKind::Interrupted {
                        self.interrupts.await_press(self.interrupts.presses());
                    }
                    return None;
                }
            };
            if piece.is_empty() {
                return None;
            }
            // Only the new piece is searched, however long the line gets.
            let ended = piece.contains(&END_OF_LINE);
            // What is over the length is read all the same, so that none of it stays.
            too_long |= typed.len() + piece.len() > LONGEST_LINE;
            if !too_long {
                typed.extend(piece);
            }
            if ended {
                break;
            }
        }
        if too_long {
            return None;
        }
        let line = typed.strip_suffix(&[END_OF_LINE])?;
        let line = line.strip_suffix(&[RETURN]).unwrap_or(line);
        let one = line.first() != Some(&END_OF_INPUT)
            && !line.contains(&END_OF_LINE)
            && !self.input.more_waiting();
        // Converted whole: a pair of units may have arrived in two pieces.
        one.then(|| String::from_utf16_lossy(line))
    }
}

/// The console that standard input reads from.
pub struct Console(HANDLE);

impl Input for Console {
    fn forget(&mut self) -> io::Result<()> {
        // SAFETY: a handle that is not a console's only makes the call fail.
        match unsafe { FlushConsoleInputBuffer(self.0) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// Not through `std::io`, which keeps waiting after Ctrl+C.
    fn read(&mut self) -> io::Result<Vec<u16>> {
        // A console cuts a line to what fits here, without a word: one that is too long must
        // still arrive as too long.
        let mut units = vec![0; LONGEST_LINE + 8];
        let mut count = 0;
        // SAFETY: `units` is writable for the length passed, and `count` for one number. A
        // read that Ctrl+C ends succeeds with nothing, and only the last error says why.
        let (read, error) = unsafe {
            SetLastError(0);
            let read = ReadConsoleW(
                self.0,
                units.as_mut_ptr().cast(),
                units.len() as u32,
                &mut count,
                ptr::null(),
            );
            (read, GetLastError())
        };
        if count == 0 && error == ERROR_OPERATION_ABORTED {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if read == 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        Ok(units.get(..count as usize).unwrap_or_default().to_vec())
    }

    fn more_waiting(&mut self) -> bool {
        /// More events than that are certainly something typed.
        const MOST: u32 = 4096;
        let mut count = 0;
        // SAFETY: `count` is writable.
        if unsafe { GetNumberOfConsoleInputEvents(self.0, &mut count) } == 0 || count > MOST {
            return true;
        }
        if count == 0 {
            return false;
        }
        let mut events = vec![INPUT_RECORD::default(); count as usize];
        let mut seen = 0;
        // SAFETY: `events` is writable for the `count` passed, and `seen` for one number.
        if unsafe { PeekConsoleInputW(self.0, events.as_mut_ptr(), count, &mut seen) } == 0 {
            return true;
        }
        events.iter().take(seen as usize).any(|event| {
            if u32::from(event.EventType) != KEY_EVENT {
                return false;
            }
            // SAFETY: the type says that the event is a key, and every field of the union
            // is plain numbers.
            let (down, unit) = unsafe {
                let key = event.Event.KeyEvent;
                (key.bKeyDown != 0, key.uChar.UnicodeChar)
            };
            // Releasing Enter, and keys such as Shift, type nothing.
            down && unit != 0
        })
    }
}

/// The person at this terminal. Questions are only for a console that takes whole lines and
/// that shows standard error: anything else cannot tell an answer from what was there already.
#[allow(dead_code, reason = "for the commands that ask, which come next")]
pub fn terminal() -> Terminal<'static, Console, io::Stderr> {
    watch_ctrl_c();
    // SAFETY: asking for a standard handle has no requirements.
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let interactive = console_mode(input).is_some_and(|mode| mode & ENABLE_LINE_INPUT != 0)
        && io::stderr().is_terminal();
    Terminal {
        input: Console(input),
        output: io::stderr(),
        interactive,
        interrupts: &INTERRUPTS,
    }
}

fn console_mode(handle: HANDLE) -> Option<u32> {
    let mut mode = 0;
    // SAFETY: a handle that is not a console's only makes the call fail.
    (unsafe { GetConsoleMode(handle, &mut mode) } != 0).then_some(mode)
}

static INTERRUPTS: LazyLock<Interrupts> = LazyLock::new(Interrupts::default);

unsafe extern "system" fn on_console_event(event: u32) -> BOOL {
    handle(&INTERRUPTS, event)
}

/// Says whether the event is dealt with, so that it does not end the program.
fn handle(interrupts: &Interrupts, event: u32) -> BOOL {
    match event {
        // Taken, and the program stops where it is safe to; or left to end it at once.
        CTRL_C_EVENT | CTRL_BREAK_EVENT => BOOL::from(interrupts.pressed()),
        _ => 0,
    }
}

/// Puts [`on_console_event`] before what Windows does with Ctrl+C.
fn watch_ctrl_c() {
    static WATCHING: Once = Once::new();
    WATCHING.call_once(|| {
        // SAFETY: the handler has the signature asked for and lives as long as the program.
        // Without it Ctrl+C ends the process, as if this were never called.
        unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) };
    });
}

/// The progress of a piece of work, which Ctrl+C cancels. While it is kept, Ctrl+C does not
/// end the program; once it is dropped, it does. A command that changes something keeps it
/// until its results are printed.
pub fn progress() -> Arc<Progress> {
    watch_ctrl_c();
    INTERRUPTS.progress()
}

/// The line of progress on the screen, which anything else said must not run into.
#[derive(Default)]
struct Status {
    /// The characters on the screen.
    drawn: usize,
}

impl Status {
    fn draw(&mut self, out: &mut impl Write, text: &str) {
        // Spaces cover what a longer text left.
        let width = self.drawn;
        // The progress is only for the eyes: what cannot be written is no error.
        _ = write!(out, "\r{text:width$}").and_then(|()| out.flush());
        self.drawn = text.chars().count();
    }

    fn clear(&mut self, out: &mut impl Write) {
        if self.drawn > 0 {
            let width = self.drawn;
            _ = write!(out, "\r{:width$}\r", "").and_then(|()| out.flush());
            self.drawn = 0;
        }
    }
}

static STATUS: Mutex<Status> = Mutex::new(Status { drawn: 0 });

/// Writes a line to standard error, also while progress is shown.
pub fn say(text: &str) {
    let mut status = lock(&STATUS);
    let mut out = io::stderr();
    status.clear(&mut out);
    // Nothing is left to report to if standard error is gone.
    _ = writeln!(out, "{text}");
}

/// Does `work`, showing how far `progress` has got if standard error is a console.
pub fn watch<T>(progress: &Progress, doing: &str, work: impl FnOnce() -> T) -> T {
    if !io::stderr().is_terminal() {
        return work();
    }
    thread::scope(|scope| {
        // Dropped when the work ends, also by a panic, which ends the thread below.
        let (working, ended) = mpsc::channel::<()>();
        scope.spawn(move || {
            while ended.recv_timeout(Duration::from_millis(200)) == Err(RecvTimeoutError::Timeout) {
                let (items, bytes) = (progress.items(), progress.bytes_done());
                if items > 0 || bytes > 0 {
                    let text = format!("{doing}: {items} items, {}", size(bytes));
                    lock(&STATUS).draw(&mut io::stderr(), &text);
                }
            }
            lock(&STATUS).clear(&mut io::stderr());
        });
        let result = work();
        drop(working);
        result
    })
}

/// A panic elsewhere leaves nothing here half done.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use super::*;

    type Log = Rc<RefCell<Vec<String>>>;

    /// Gives its pieces one read at a time, and notes what was done with it.
    struct Scripted<'a> {
        log: Log,
        pieces: VecDeque<Vec<u16>>,
        more: bool,
        /// Ctrl+C is pressed while the read waits.
        press: Option<&'a Interrupts>,
    }

    impl Input for Scripted<'_> {
        fn forget(&mut self) -> io::Result<()> {
            self.log.borrow_mut().push("forget".to_string());
            Ok(())
        }

        fn read(&mut self) -> io::Result<Vec<u16>> {
            self.log.borrow_mut().push("read".to_string());
            if let Some(interrupts) = self.press.take() {
                interrupts.pressed();
            }
            Ok(self.pieces.pop_front().unwrap_or_default())
        }

        fn more_waiting(&mut self) -> bool {
            self.more
        }
    }

    struct Shown(Log);

    impl Write for Shown {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let text = String::from_utf8_lossy(buf).into_owned();
            self.0.borrow_mut().push(format!("show {text}"));
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn input(pieces: &[&'static str]) -> Scripted<'static> {
        Scripted {
            log: Log::default(),
            pieces: pieces.iter().map(|piece| units(piece)).collect(),
            more: false,
            press: None,
        }
    }

    fn answer(input: Scripted<'_>, interrupts: &Interrupts) -> Option<String> {
        Terminal {
            input,
            output: Vec::new(),
            interactive: true,
            interrupts,
        }
        .ask("Go on?")
    }

    #[test]
    fn an_answer_is_one_whole_line() {
        for (pieces, expected) in [
            (&["yes\r\n"][..], Some("yes")),
            (&["yes\n"], Some("yes")),
            (&["y", "es\r\n"], Some("yes")),
            (&["\r\n"], Some("")),
            (&["yes"], None),
            (&["yes\r\nyes\r\n"], None),
            (&["yes\r\nno"], None),
            (&[], None),
        ] {
            let got = answer(input(pieces), &Interrupts::default());

            assert_eq!(got.as_deref(), expected, "{pieces:?}");
        }
    }

    #[test]
    fn more_waiting_behind_the_line_is_no_answer() {
        let waiting = Scripted {
            more: true,
            ..input(&["yes\n"])
        };

        assert_eq!(answer(waiting, &Interrupts::default()), None);
    }

    #[test]
    fn what_came_before_the_question_is_dropped_before_it_is_shown() {
        let scripted = input(&["yes\n"]);
        let log = scripted.log.clone();
        let interrupts = Interrupts::default();
        let mut terminal = Terminal {
            input: scripted,
            output: Shown(log.clone()),
            interactive: true,
            interrupts: &interrupts,
        };

        assert_eq!(terminal.ask("Go on?").as_deref(), Some("yes"));

        let log = log.borrow();
        assert_eq!(log.first().map(String::as_str), Some("forget"), "{log:?}");
        let shown = log.iter().position(|step| step.contains("Go on?")).unwrap();
        let read = log.iter().position(|step| step == "read").unwrap();
        assert!(shown < read, "{log:?}");
    }

    #[test]
    fn ctrl_c_while_a_question_waits_is_no_answer() {
        let interrupts = Interrupts::default();
        let pressed = Scripted {
            press: Some(&interrupts),
            ..input(&["yes\n"])
        };

        assert_eq!(answer(pressed, &interrupts), None);
    }

    #[test]
    fn a_press_before_the_question_is_no_answer_and_nothing_is_read() {
        let interrupts = Interrupts::default();
        let _work = interrupts.progress();
        interrupts.pressed();
        let scripted = input(&["yes\n"]);
        let log = scripted.log.clone();

        assert_eq!(answer(scripted, &interrupts), None);
        assert!(!log.borrow().iter().any(|step| step == "read"));
    }

    #[test]
    fn a_press_while_the_question_is_shown_is_not_waited_out() {
        struct Pressing<'a>(&'a Interrupts);
        impl Write for Pressing<'_> {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                assert!(self.0.pressed(), "a question is at stake");
                Ok(())
            }
        }
        let interrupts = Interrupts::default();
        let mut terminal = Terminal {
            input: input(&["yes\n"]),
            output: Pressing(&interrupts),
            interactive: true,
            interrupts: &interrupts,
        };

        assert_eq!(terminal.ask("Go on?"), None);
        assert!(
            !terminal
                .input
                .log
                .borrow()
                .iter()
                .any(|step| step == "read")
        );
    }

    /// A console ends the read before it tells the program of the key.
    #[test]
    fn a_read_cut_short_waits_for_the_press_that_cut_it() {
        struct CutShort;
        impl Input for CutShort {
            fn forget(&mut self) -> io::Result<()> {
                Ok(())
            }

            fn read(&mut self) -> io::Result<Vec<u16>> {
                Err(io::ErrorKind::Interrupted.into())
            }

            fn more_waiting(&mut self) -> bool {
                false
            }
        }
        let interrupts = Interrupts::default();

        thread::scope(|scope| {
            let press = scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                interrupts.pressed()
            });
            let mut terminal = Terminal {
                input: CutShort,
                output: Vec::new(),
                interactive: true,
                interrupts: &interrupts,
            };

            assert_eq!(terminal.ask("Go on?"), None);
            assert!(press.join().unwrap(), "the press found the question gone");
        });
    }

    #[test]
    fn an_earlier_press_is_not_taken_for_the_one_that_cut_the_read() {
        /// A press that leaves the read waiting, as Ctrl+Break does, then one that ends it.
        struct PressedThenCutShort<'a>(&'a Interrupts);
        impl Input for PressedThenCutShort<'_> {
            fn forget(&mut self) -> io::Result<()> {
                Ok(())
            }

            fn read(&mut self) -> io::Result<Vec<u16>> {
                assert!(self.0.pressed());
                Err(io::ErrorKind::Interrupted.into())
            }

            fn more_waiting(&mut self) -> bool {
                false
            }
        }
        let interrupts = Interrupts::default();

        thread::scope(|scope| {
            let press = scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                interrupts.pressed()
            });
            let mut terminal = Terminal {
                input: PressedThenCutShort(&interrupts),
                output: Vec::new(),
                interactive: true,
                interrupts: &interrupts,
            };

            assert_eq!(terminal.ask("Go on?"), None);
            assert!(press.join().unwrap(), "the press found the question gone");
        });
    }

    #[test]
    fn a_line_is_put_together_before_it_is_read_as_text() {
        let whole = units("a\u{1f525}b\u{1a}yes\r\n");
        // Cut inside the pair, and before the character that ends input at a line's start.
        for cuts in [[2, 4], [1, 5]] {
            let mut scripted = input(&[]);
            scripted.pieces = [
                &whole[..cuts[0]],
                &whole[cuts[0]..cuts[1]],
                &whole[cuts[1]..],
            ]
            .map(<[u16]>::to_vec)
            .into();

            let got = answer(scripted, &Interrupts::default());

            assert_eq!(got.as_deref(), Some("a\u{1f525}b\u{1a}yes"), "{cuts:?}");
        }
    }

    #[test]
    fn a_line_that_starts_with_the_end_of_input_is_no_answer() {
        let got = answer(input(&["\u{1a}yes\r\n"]), &Interrupts::default());

        assert_eq!(got, None);
    }

    #[test]
    fn a_line_too_long_is_thrown_away_to_its_end() {
        let interrupts = Interrupts::default();
        let mut scripted = input(&[]);
        scripted.pieces = vec![units(&"a".repeat(512)); 100].into();
        scripted.pieces.push_back(units("yes\r\n"));
        let log = scripted.log.clone();
        let mut terminal = Terminal {
            input: scripted,
            output: Vec::new(),
            interactive: true,
            interrupts: &interrupts,
        };

        assert_eq!(terminal.ask("Go on?"), None);

        assert!(terminal.input.pieces.is_empty(), "left in the console");
        assert_eq!(log.borrow().last().map(String::as_str), Some("forget"));
    }

    #[test]
    fn what_is_left_of_a_refused_paste_is_dropped() {
        let interrupts = Interrupts::default();
        for scripted in [
            input(&["yes\r\nmore\r\n"]),
            Scripted {
                more: true,
                ..input(&["yes\n"])
            },
        ] {
            let log = scripted.log.clone();

            assert_eq!(answer(scripted, &interrupts), None);
            assert_eq!(log.borrow().last().map(String::as_str), Some("forget"));
        }
    }

    #[test]
    fn a_press_is_taken_only_while_something_is_at_stake() {
        let interrupts = Interrupts::default();
        assert_eq!(handle(&interrupts, CTRL_C_EVENT), 0, "nothing yet");

        let work = interrupts.progress();
        assert!(
            !work.is_cancelled(),
            "a press that ends the program is not kept"
        );
        assert_eq!(handle(&interrupts, CTRL_C_EVENT), 1);
        drop(work);
        assert_eq!(handle(&interrupts, CTRL_BREAK_EVENT), 0, "work over");

        // A question that was answered holds nothing either. None was pressed there yet.
        let interrupts = Interrupts::default();
        let answered = answer(input(&["yes\n"]), &interrupts);
        assert_eq!(answered.as_deref(), Some("yes"));
        assert_eq!(handle(&interrupts, CTRL_C_EVENT), 0);
    }

    #[test]
    fn without_a_terminal_nothing_is_asked_or_read() {
        let scripted = input(&["yes\n"]);
        let log = scripted.log.clone();
        let interrupts = Interrupts::default();
        let mut terminal = Terminal {
            input: scripted,
            output: Shown(log.clone()),
            interactive: false,
            interrupts: &interrupts,
        };

        assert!(!terminal.is_interactive());
        assert_eq!(terminal.ask("Go on?"), None);
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn a_question_that_cannot_be_shown_is_not_answered() {
        struct Gone;
        impl Write for Gone {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let interrupts = Interrupts::default();
        let mut terminal = Terminal {
            input: input(&["yes\n"]),
            output: Gone,
            interactive: true,
            interrupts: &interrupts,
        };

        assert_eq!(terminal.ask("Go on?"), None);
        assert!(
            terminal
                .input
                .log
                .borrow()
                .iter()
                .all(|step| step != "read")
        );
    }

    #[test]
    fn ctrl_c_and_ctrl_break_are_taken_every_time_and_the_rest_is_not() {
        let interrupts = Interrupts::default();
        let _work = interrupts.progress();
        for (times, event) in [CTRL_C_EVENT, CTRL_C_EVENT, CTRL_BREAK_EVENT]
            .into_iter()
            .enumerate()
        {
            assert_eq!(handle(&interrupts, event), 1);
            assert_eq!(interrupts.presses(), times + 1);
        }
        // Closing the window ends the program as before.
        assert_eq!(handle(&interrupts, 2), 0);
        assert_eq!(interrupts.presses(), 3);
    }

    #[test]
    fn the_progress_line_is_covered_before_anything_else_is_written() {
        let mut status = Status::default();
        let mut out = Vec::new();

        status.draw(&mut out, "10 items");
        status.draw(&mut out, "9 B");
        status.clear(&mut out);
        status.clear(&mut out);

        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\r10 items\r9 B     \r   \r"
        );
    }

    #[test]
    fn every_press_cancels_the_work_at_hand_and_what_comes_after() {
        let interrupts = Interrupts::default();
        let first = interrupts.progress();
        assert!(!first.is_cancelled());

        interrupts.pressed();
        assert!(first.is_cancelled());
        interrupts.pressed();

        assert!(interrupts.progress().is_cancelled());
    }
}

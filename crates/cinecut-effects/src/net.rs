//! The second net behind Cinecut's own check: `usvg` and `resvg` report what they skip only as
//! warnings through the `log` crate (a colour they cannot read, a font they cannot find, an
//! image they cannot decode). The thread that draws catches them, and each one is an error.
//!
//! The logger is installed once for the process and prints nothing. If another logger was
//! installed first, nothing is caught and Cinecut's own check stands alone.

use std::cell::RefCell;
use std::sync::Once;

struct Net;

static NET: Net = Net;
static INSTALL: Once = Once::new();

thread_local! {
    static CAUGHT: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Messages kept per run: the first is the one reported.
const KEEP: usize = 16;

impl log::Log for Net {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        meta.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record) {
        if record.level() > log::Level::Warn {
            return;
        }
        CAUGHT.with(|c| {
            if let Ok(mut c) = c.try_borrow_mut()
                && let Some(list) = c.as_mut()
                && list.len() < KEEP
            {
                list.push(record.args().to_string());
            }
        });
    }

    fn flush(&self) {}
}

/// Runs `f` and returns the warnings logged on this thread meanwhile.
pub(crate) fn catch<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    INSTALL.call_once(|| {
        if log::set_logger(&NET).is_ok() {
            log::set_max_level(log::LevelFilter::Warn);
        }
    });
    let before = CAUGHT.with(|c| c.replace(Some(Vec::new())));
    let out = f();
    let caught = CAUGHT.with(|c| c.replace(before)).unwrap_or_default();
    (out, caught)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_of_this_thread_are_caught_and_nothing_else() {
        let ((), caught) = catch(|| {
            log::warn!("one");
            log::info!("not a warning");
            std::thread::spawn(|| log::warn!("another thread"))
                .join()
                .unwrap();
        });
        assert_eq!(caught, vec!["one".to_string()]);
        let ((), again) = catch(|| ());
        assert!(again.is_empty());
    }
}

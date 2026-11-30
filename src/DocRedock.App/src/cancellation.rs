//! Cooperative cancellation for conversions running on a background thread.
use std::{
    cell::RefCell,
    error::Error as StdError,
    fmt, io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use crate::Error;

thread_local! {
    static CURRENT: RefCell<Option<Token>> = const { RefCell::new(None) };
}

#[derive(Clone, Default)]
pub struct Token(Arc<AtomicBool>);

impl Token {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// Installs this token for the duration of a synchronous App operation.
    pub fn run<T>(&self, operation: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
        let _scope = Scope(CURRENT.replace(Some(self.clone())));
        checkpoint()?;
        operation()
    }
}

struct Scope(Option<Token>);

impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.replace(self.0.take());
    }
}

#[derive(Debug)]
struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The operation was cancelled.")
    }
}

impl StdError for Cancelled {}

pub fn was_cancelled(error: &Error) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> = Some(error);
    while let Some(error) = current {
        if error.is::<Cancelled>() {
            return true;
        }
        current = if let Some(io_error) = error.downcast_ref::<io::Error>() {
            io_error.get_ref().map(|source| source as &dyn StdError)
        } else {
            error.source()
        };
    }
    false
}

pub(crate) fn checkpoint() -> io::Result<()> {
    if CURRENT.with_borrow(|current| current.as_ref().is_some_and(Token::is_cancelled)) {
        // Interrupted is retried automatically by read_to_end and copy.
        return Err(io::Error::other(Cancelled));
    }
    Ok(())
}

pub(crate) fn reading<R: io::Read>(input: R) -> impl io::Read {
    struct Checked<R>(R);
    impl<R: io::Read> io::Read for Checked<R> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            checkpoint()?;
            self.0.read(bytes)
        }
    }
    Checked(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_scopes_are_thread_local_and_restore_after_use() {
        let outer = Token::default();
        let inner = Token::default();
        inner.cancel();
        outer
            .run(|| {
                assert!(was_cancelled(
                    &inner
                        .run(|| -> Result<(), Error> {
                            panic!("a pre-cancelled operation must not start")
                        })
                        .unwrap_err()
                ));
                checkpoint()?;
                outer.cancel();
                assert!(std::thread::spawn(checkpoint).join().unwrap().is_ok());
                Err::<(), Error>(checkpoint().unwrap_err().into())
            })
            .inspect_err(|error| assert!(was_cancelled(error)))
            .unwrap_err();
        assert!(checkpoint().is_ok());
    }
}

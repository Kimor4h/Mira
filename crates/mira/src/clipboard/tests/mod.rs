use super::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Default)]
struct FakeState {
    text: Option<String>,
    revision: Option<NonZeroU32>,
    reads: usize,
    unavailable: bool,
    fail_write: bool,
}

#[derive(Clone, Default)]
struct FakeClipboard(Rc<RefCell<FakeState>>);

impl Backend for FakeClipboard {
    fn revision(&self) -> Option<NonZeroU32> {
        self.0.borrow().revision
    }

    fn get_text(&mut self) -> Result<String, ClipboardError> {
        let mut state = self.0.borrow_mut();
        state.reads += 1;
        if state.unavailable {
            return Err(ClipboardError::Unavailable);
        }
        state
            .text
            .clone()
            .ok_or(ClipboardError::ContentNotAvailable)
    }

    fn replace(&mut self, text: &str, stamp: Option<Stamp>) -> Result<Write, ClipboardError> {
        replace_checked(self.get_text(), self.revision(), stamp, text, |value| {
            let mut state = self.0.borrow_mut();
            if state.fail_write || state.unavailable {
                return Err(ClipboardError::Unavailable);
            }
            state.text = Some(value.to_owned());
            Ok(())
        })
    }
}

fn fake_worker(shared: &Rc<RefCell<FakeState>>) -> Worker<FakeClipboard> {
    let clipboard = FakeClipboard(shared.clone());
    Worker::with_retry(move || Some(clipboard.clone()), Duration::ZERO)
}

mod backend_io;
mod revisions;
mod text;

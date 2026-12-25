//! The system's file and folder chooser, behind one seam (R8).
//!
//! An in-band transfer asks for files to send or a folder to save into while the
//! remote program waits, and its answer - or the user's cancel - has to reach the
//! remote end. The window asks through [`choose_paths`] so a test can stand in for the
//! system dialog, which the GPUI test platform does not have: with
//! [`ScriptedPrompts`] installed, every request waits in a queue until the test
//! answers it.

use std::path::PathBuf;

use futures_channel::oneshot;
use gpui::App;

/// What the chooser offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathRequest {
    /// Files can be chosen.
    pub files: bool,
    /// Directories can be chosen.
    pub directories: bool,
    /// More than one entry can be chosen.
    pub multiple: bool,
}

impl PathRequest {
    /// One file.
    pub const FILE: Self = Self {
        files: true,
        directories: false,
        multiple: false,
    };

    /// One or more files.
    pub const FILES: Self = Self {
        files: true,
        directories: false,
        multiple: true,
    };

    /// One directory.
    pub const DIRECTORY: Self = Self {
        files: false,
        directories: true,
        multiple: false,
    };
}

/// Asks the user for paths. The answer is `None` when the dialog was cancelled or
/// could not be shown.
pub fn choose_paths(cx: &mut App, request: PathRequest) -> oneshot::Receiver<Option<Vec<PathBuf>>> {
    let (sender, receiver) = oneshot::channel();
    #[cfg(test)]
    if let Some(scripted) = cx.try_global::<ScriptedPrompts>() {
        scripted.0.borrow_mut().push_back((request, sender));
        return receiver;
    }
    let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: request.files,
        directories: request.directories,
        multiple: request.multiple,
        prompt: None,
    });
    cx.foreground_executor()
        .spawn(async move {
            let paths = match answer.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => Some(paths),
                _ => None,
            };
            let _ = sender.send(paths);
        })
        .detach();
    receiver
}

/// The requests a test has not answered yet, oldest first.
#[cfg(test)]
type Waiting = std::collections::VecDeque<(PathRequest, oneshot::Sender<Option<Vec<PathBuf>>>)>;

/// The dialogs a test answers in place of the system's.
#[cfg(test)]
#[derive(Default)]
pub struct ScriptedPrompts(pub std::rc::Rc<std::cell::RefCell<Waiting>>);

#[cfg(test)]
impl gpui::Global for ScriptedPrompts {}

#[cfg(test)]
impl ScriptedPrompts {
    /// Installs the stand-in; returns a handle to answer it.
    pub fn install(cx: &mut App) -> Self {
        let prompts = Self::default();
        cx.set_global(Self(prompts.0.clone()));
        prompts
    }

    /// The requests waiting for an answer, oldest first.
    #[must_use]
    pub fn pending(&self) -> Vec<PathRequest> {
        self.0
            .borrow()
            .iter()
            .map(|(request, _)| *request)
            .collect()
    }

    /// Answers the oldest request; returns what it asked for.
    pub fn answer(&self, paths: Option<Vec<PathBuf>>) -> Option<PathRequest> {
        let (request, sender) = self.0.borrow_mut().pop_front()?;
        let _ = sender.send(paths);
        Some(request)
    }
}

//! A hook after every step on disk. It does nothing, except in tests: there, it is where the power goes out.

/// `durable`: how much of `file` is known to be durable, if this step changed it.
#[cfg(not(test))]
#[inline(always)]
pub fn step(_file: &std::path::Path, _durable: Option<u64>) {}

#[cfg(test)]
pub use recorder::step;

#[cfg(test)]
pub mod recorder {
    use crate::files::{INDEX, LOCK};
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// What the disk would hold if the power went out at some step.
    pub struct Copy {
        pub dir: PathBuf,
        /// The value of [`Recording::mark`] at that moment
        pub mark: usize,
    }

    pub struct Recording {
        into: PathBuf,
        pub copies: Vec<Copy>,
        durable: HashMap<PathBuf, u64>,
        pub mark: usize,
    }

    static RECORDINGS: Mutex<Option<HashMap<PathBuf, Recording>>> = Mutex::new(None);

    /// From now on, copies `store` into a new directory inside `into` after each step.
    pub fn start(store: &Path, into: &Path) {
        let recording = Recording {
            into: into.into(),
            copies: vec![],
            durable: HashMap::new(),
            mark: 0,
        };
        let mut all = RECORDINGS.lock().unwrap();
        all.get_or_insert_default().insert(store.into(), recording);
    }

    pub fn set_mark(store: &Path, mark: usize) {
        let mut all = RECORDINGS.lock().unwrap();
        all.as_mut().unwrap().get_mut(store).unwrap().mark = mark;
    }

    pub fn finish(store: &Path) -> Vec<Copy> {
        let mut all = RECORDINGS.lock().unwrap();
        all.as_mut().unwrap().remove(store).unwrap().copies
    }

    pub fn step(file: &Path, durable: Option<u64>) {
        let dir = file.parent().unwrap();
        let mut all = RECORDINGS.lock().unwrap();
        let Some(recording) = all.as_mut().and_then(|all| all.get_mut(dir)) else {
            return;
        };
        if let Some(len) = durable {
            recording.durable.insert(file.into(), len);
        }
        // Two outages: everything written had reached the disk, or only what was known to be durable
        for everything in [true, false] {
            let copy = recording.into.join(recording.copies.len().to_string());
            fs::create_dir_all(&copy).unwrap();
            for item in fs::read_dir(dir).unwrap() {
                let from = item.unwrap().path();
                let name = from.file_name().unwrap();
                let to = copy.join(name);
                if fs::copy(&from, &to).is_err() {
                    continue; // removed in the meantime
                }
                if !everything && name != INDEX && name != LOCK {
                    let known = recording.durable.get(&from).copied().unwrap_or(0);
                    let file = fs::File::options().write(true).open(&to).unwrap();
                    let len = file.metadata().unwrap().len();
                    file.set_len(len.min(known)).unwrap();
                }
            }
            recording.copies.push(Copy {
                dir: copy,
                mark: recording.mark,
            });
        }
    }
}

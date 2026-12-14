//! SWEEP: stand-in for `cc_job::sweep_stale`, which is being added to cc-job
//! on another branch. Delete this file (and `mod sweep_shim;` in lib.rs) at
//! merge and call `cc_job::sweep_stale` in `sweep_stale_files` instead.
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Same signature as `cc_job::sweep_stale`; does nothing.
pub fn sweep_stale(_temp_root: &Path, _output_dirs: &[PathBuf], _older_than: Duration) {}

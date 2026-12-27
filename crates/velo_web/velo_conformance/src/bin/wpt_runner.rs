use std::{env, path::Path, process::ExitCode};
use velo_conformance::{run_external_wpt_dir, run_wpt_suite};
fn main() -> Result<ExitCode, serde_json::Error> {
    let summary = match env::args_os().nth(1) {
        Some(root) => run_external_wpt_dir(Path::new(&root)),
        None => run_wpt_suite(),
    };
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(if summary.failed == 0 && summary.passed > 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

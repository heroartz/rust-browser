use std::{env, path::Path, process::ExitCode};
use velo_conformance::{run_external_test262_dir, run_test262_subset};
fn main() -> Result<ExitCode, serde_json::Error> {
    let summary = match env::args_os().nth(1) {
        Some(root) => run_external_test262_dir(Path::new(&root), None),
        None => run_test262_subset(),
    };
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(if summary.failed == 0 && summary.passed > 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

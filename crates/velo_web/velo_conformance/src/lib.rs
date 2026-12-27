//! `velo-conformance` — Automated Test262 Runner (`test262_runner`), Deterministic
//! Pixel-Diff Rendering Harness (`pixel_diff_harness`), and End-to-End Standard SPA
//! Regression Profiles (Video SPA + E2EE Messaging SPA).

pub mod pixel_diff;
pub mod spa_profiles;
pub mod test262;
pub mod wpt;
pub use wpt::{run_external_wpt_dir, run_wpt_suite};

pub use pixel_diff::{
    PixelDiffResult, compare_framebuffers, render_html_to_framebuffer, run_pixel_diff_suite,
};
pub use spa_profiles::{SpaProfileReport, run_e2ee_messaging_spa_profile, run_video_spa_profile};
pub use test262::{
    Test262CaseResult, Test262Metadata, parse_test262_frontmatter, run_external_test262_dir,
    run_test262_case, run_test262_subset,
};

use serde::{Deserialize, Serialize};

/// Standardized result record for conformance test suites.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConformanceSummary {
    pub suite: String,
    pub passed: usize,
    pub failed: usize,
    pub pending: usize,
    #[serde(default)]
    pub failures: Vec<String>,
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn rejects_wrong_error_type_phase_and_signed_zero() {
        assert_eq!(
            run_test262_case(
                "assert.throws(TypeError, function(){ null.foo; }); assert.throws(RangeError, function(){ throw new RangeError(); });"
            ),
            Test262CaseResult::Passed
        );
        for source in [
            "/*---\nnegative:\n  phase: runtime\n  type: RangeError\n---*/ null.foo;",
            "/*---\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/ null.foo;",
            "assert.sameValue(0, -0);",
            "assert.throws(TypeError, function(){ throw 42; });",
        ] {
            assert!(
                matches!(run_test262_case(source), Test262CaseResult::Failed(_)),
                "{source}"
            );
        }
    }

    #[test]
    fn pixel_tolerance_includes_alpha_and_counts_pixels_once() {
        let fb = render_html_to_framebuffer("<div></div>", "", 2, 1);
        let mut expected = fb.pixels.clone();
        expected[3] ^= 3;
        expected[4] ^= 5;
        expected[5] ^= 5;
        let result = compare_framebuffers("rgba", &fb, &expected, 3, 1);
        assert!(result.passed);
        assert_eq!((result.mismatched_pixels, result.max_channel_delta), (1, 5));
        assert!(!compare_framebuffers("rgba", &fb, &expected, 2, 1).passed);
        assert!(!compare_framebuffers("short", &fb, &expected[..4], 255, 2).passed);
    }

    #[test]
    fn test262_core_subset_and_external_directory_scanner_pass() {
        let summary = run_test262_subset();
        assert_eq!(
            summary.failed, 0,
            "Test262 core subset failures: {:?}",
            summary.failures
        );
        assert!(summary.passed >= 16);

        // Verify external directory scanner against a temporary Test262-format fixture tree
        let tmp_dir = std::env::temp_dir().join(format!("velo_test262_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let test = tmp_dir.join("test/language");
        let harness = tmp_dir.join("harness");
        std::fs::create_dir_all(&test).expect("mkdir");
        std::fs::create_dir_all(&harness).expect("mkdir");
        std::fs::write(harness.join("helper.js"), "function answer(){return 42;}").expect("helper");
        std::fs::write(
            test.join("pass_case.js"),
            "/*---\nincludes: [helper.js]\n---*/\nassert.sameValue(6 * 7, answer());\n",
        )
        .expect("write pass");
        std::fs::write(
            test.join("neg_case.js"),
            "/*---\ndescription: negative runtime\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nnull.foo;\n",
        )
        .expect("write neg");
        std::fs::write(test.join("helper_FIXTURE.js"), "throw new Error('skip');")
            .expect("write fixture");

        let ext = run_external_test262_dir(&tmp_dir, None);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert_eq!(ext.passed, 2);
        assert_eq!(ext.failed, 0);
    }

    #[test]
    fn pixel_diff_harness_verifies_block_flex_grid_and_shadow_dom_scenes() {
        let summary = run_pixel_diff_suite();
        assert_eq!(
            summary.failed, 0,
            "Pixel-diff conformance failures: {:?}",
            summary.failures
        );
        assert_eq!(summary.passed, 4);
    }

    #[test]
    fn video_spa_conformance_profile_passes_end_to_end() {
        let report = run_video_spa_profile();
        assert!(
            report.passed,
            "Video SPA profile failed: {:?} (passed checks: {:?})",
            report.error, report.checks
        );
        assert_eq!(report.checks.len(), 6);
    }

    #[test]
    fn e2ee_messaging_spa_conformance_profile_passes_end_to_end() {
        let report = run_e2ee_messaging_spa_profile();
        assert!(
            report.passed,
            "E2EE Messaging SPA profile failed: {:?} (passed checks: {:?})",
            report.error, report.checks
        );
        assert_eq!(report.checks.len(), 4);
    }
}

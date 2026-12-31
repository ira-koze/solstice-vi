//! The sun's ray traced shadows cut leaves out of their cards (`Darner-upstream 4b97ea6`, PR #1227).
//! Each quality and each kind of tile is a program of its own across 20 `RTShadowTrace32*` programs
//! (16 with per-site `siteN_commits` bodies + 4 refactored into `shadowCommits` / `shadow_commits`
//! with `LARP_SUN_BLOCK`), totaling 256 ray-query sites so no quality/tile variant is left with solid cards.
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace")
}

#[test]
fn sun_shadow_record_branches_test_the_candidate_uv_before_commit() {
    let (mut regular, mut distant, mut sites, mut factored_calls) = (0, 0, 0, 0);
    for entry in fs::read_dir(dir()).unwrap() {
        let name = entry.unwrap().path();
        if !name.to_string_lossy().ends_with(".compute.hlsl") {
            continue;
        }
        let source = fs::read_to_string(&name).unwrap();
        let header = source.lines().next().unwrap();
        if header.contains("compute: CS_RTDistantShadowTrace") {
            // Far shadows have no such body.
            assert!(!source.contains("sun_uv_alpha"), "{header}");
            distant += 1;
        }
        if !header.contains("compute: RTShadowTrace32") {
            continue;
        }
        regular += 1;
        assert!(source.contains("#include \"sun_uv_alpha.hlsli\""), "{header}");
        let traces = source.matches(".TraceRayInline(").count();
        assert!(traces > 0, "{header}: expected TraceRayInline sites");

        if source.contains("bool shadowCommits(") {
            // Factored near+far helper (1250dc0656b3c091, fb515ca95d694c18):
            // 1 shared shadowCommits body calling sun_uv_alpha_passes + `traces` shadowCandidates calls passing sun_radius.
            assert_eq!(source.matches("sun_uv_alpha_passes(").count(), 1, "{header}");
            assert!(
                source.contains("rq.CandidatePrimitiveIndex(), rq.CandidateTriangleBarycentrics()"),
                "{header}"
            );
            assert!(source.contains("rq.CandidateTriangleRayT() * sun_radius"), "{header}");
            let calls = source.matches("shadowCandidates(rq, _133, ").count();
            assert_eq!(calls, traces, "{header}: every TraceRayInline site must pass sun_radius");
            factored_calls += calls;
            sites += calls;
        } else if source.contains("bool shadow_commits(") {
            // Factored far-only helper (534b3645dd344ab2, 813783478ebb80e6):
            // 1 shared shadow_commits body calling sun_uv_alpha_passes + `traces` shadow_commits calls passing sun_radius.
            assert_eq!(source.matches("sun_uv_alpha_passes(").count(), 1, "{header}");
            assert!(
                source.contains("rq.CandidatePrimitiveIndex(), rq.CandidateTriangleBarycentrics()"),
                "{header}"
            );
            assert!(source.contains("rq.CandidateTriangleRayT() * sun_radius"), "{header}");
            let calls = source.matches("shadow_commits(views, rq_origin, rq_direction, ").count();
            assert_eq!(calls, traces, "{header}: every TraceRayInline site must pass sun_radius");
            factored_calls += calls;
            sites += calls;
        } else {
            // Unfactored per-site `siteN_commits` bodies (16 programs): exact upstream 4b97ea6 check.
            let queries = source.matches(".CommitNonOpaqueTriangleHit();").count();
            assert_eq!(queries, traces, "{header}");
            let args = "rq.CandidatePrimitiveIndex(), rq.CandidateTriangleBarycentrics()";
            assert_eq!(source.matches(args).count(), queries, "{header}");
            let mut bodies = 0;
            let mut lines = source.lines().map(str::trim);
            while let Some(line) = lines.next() {
                if line.contains("3u == (7u & asuint(asfloat(heap_") {
                    let decision = line.split_whitespace().next().unwrap();
                    let guard = format!("if ({decision} != 0u && !sun_uv_alpha_passes(");
                    assert!(lines.next().unwrap().starts_with(&guard), "{header} {line}");
                    assert_eq!(lines.next().unwrap(), format!("{decision} = 0u;"), "{header}");
                    bodies += 1;
                }
            }
            assert_eq!(bodies, queries, "{header}");
            assert_eq!(source.matches("sun_uv_alpha_passes(").count(), queries, "{header}");
            sites += bodies;
        }
    }
    assert_eq!((regular, sites, factored_calls, distant), (20, 256, 96, 4));
}

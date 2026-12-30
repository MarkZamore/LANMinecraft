use super::*;

#[test]
fn r04_verified_cache_reports_its_own_release_before_fetching_the_new_file() {
    let (_root, store) = fixture();
    publish(&store.updates.child("Ready").unwrap(), 559, b"old bytes");
    let mut events = vec![];
    let next = check_with(
        &store,
        "current",
        |p| {
            events.push(p);
            true
        },
        || Ok(channel(&store)),
    )
    .unwrap();
    assert_eq!(events[0].stage, Stage::Cached(559));
    events.dedup();
    assert_eq!(
        events,
        [
            Progress {
                stage: Stage::Cached(559),
                downloaded: 0,
                total: 0
            },
            Progress {
                stage: Stage::Starting(560),
                downloaded: 0,
                total: 9
            },
            Progress {
                stage: Stage::Downloading(560),
                downloaded: 9,
                total: 9
            },
        ]
    );
    assert_eq!(next, Some(release(560, b"new bytes")));
    assert_eq!(store.ready("current").unwrap(), next);
}

#[test]
fn r04_progress_distinguishes_manifest_failure_from_corrupt_complete_payload() {
    let (_root, store) = fixture();
    for invalid_manifest in [true, false] {
        let mut events = vec![];
        let mut source = channel(&store);
        if invalid_manifest {
            source.pointer.schema_version = 3;
            source.delivery = Delivery::Forbid;
        } else {
            source.payload = b"bad bytes";
        }
        let result = check_with(
            &store,
            "current",
            |p| {
                events.push(p);
                true
            },
            || Ok(source),
        );
        assert!(result.is_err());
        assert_eq!(events[0].stage, Stage::Checking);
        if invalid_manifest {
            assert!(events.iter().all(|p| p.stage == Stage::Checking));
        } else {
            assert!(events.iter().any(|p| p.stage == Stage::Starting(560)));
            assert!(events.contains(&Progress {
                stage: Stage::Downloading(560),
                downloaded: 9,
                total: 9,
            }));
        }
        assert!(store.ready("current").unwrap().is_none());
        assert_no_staging(&store);
    }
}

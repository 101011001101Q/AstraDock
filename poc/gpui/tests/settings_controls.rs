use astradock_gpui_prototype::{
    config::{self, MonitorProfile, Settings},
    dock::region_geometry::MaskShape,
    settings::{
        params::{self, ParamKind, ParamValue},
        DirectoryConfigSource, SettingsSession,
    },
};

fn fixture() -> (tempfile::TempDir, DirectoryConfigSource, SettingsSession) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        monitors: vec![MonitorProfile {
            id: "TEST-MONITOR".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    config::save_to_dir(dir.path(), &settings).unwrap();
    let source = DirectoryConfigSource::new(dir.path(), Some("TEST-MONITOR".into()));
    let session = SettingsSession::open(
        &source,
        &["TEST-MONITOR".into()],
        Some("TEST-MONITOR"),
        None,
    );
    (dir, source, session)
}

#[test]
fn corner_slider_uses_its_full_range_and_preserves_legacy_storage() {
    let (dir, source, mut session) = fixture();
    assert_eq!(
        params::profile_number(&session.profile(), "cornerRadius"),
        1.0
    );
    for (slider, ratio) in [(0.0, 0.0), (0.5, 0.25), (1.0, 0.5)] {
        session
            .set_param("cornerRadius", ParamValue::Number(slider))
            .unwrap();
        let appearance = session.build_preview();
        assert_eq!(appearance.params["cornerRadius"], ratio);
        let geometry = MaskShape::new(0.9, true, appearance.params["cornerRadius"]);
        assert_eq!(geometry.corner_ratio, ratio);
        session.save(&source).unwrap();
        let saved = config::load_from_dir(dir.path()).settings;
        let monitor = saved.profile("TEST-MONITOR").unwrap();
        assert_eq!(monitor.params["cornerRadius"], ratio);
        assert_eq!(params::profile_number(monitor, "cornerRadius"), slider);
    }
    session.reset_param("cornerRadius").unwrap();
    assert_eq!(
        params::profile_number(&session.profile(), "cornerRadius"),
        1.0
    );
}

#[test]
fn every_visible_parameter_accepts_its_endpoints_and_survives_reopening() {
    for spec in params::PARAMS
        .iter()
        .filter(|spec| spec.key != "enableDebug")
    {
        let (_dir, source, mut session) = fixture();
        let values = match spec.kind {
            ParamKind::Bool => [ParamValue::Bool(false), ParamValue::Bool(true)],
            ParamKind::Number { min, max, .. } => {
                [ParamValue::Number(min), ParamValue::Number(max)]
            }
        };
        for value in values {
            session
                .set_param(spec.key, value)
                .unwrap_or_else(|error| panic!("{0}: {error}", spec.key));
            session.save(&source).unwrap();
            let reopened = SettingsSession::open(
                &source,
                &["TEST-MONITOR".into()],
                Some("TEST-MONITOR"),
                None,
            );
            let profile = reopened.profile();
            match value {
                ParamValue::Bool(expected) => assert_eq!(
                    params::effective_bool(&profile.params, spec.key),
                    expected,
                    "{}",
                    spec.key
                ),
                ParamValue::Number(expected) => assert!(
                    (params::profile_number(&profile, spec.key) - expected).abs() < 1e-9,
                    "{}",
                    spec.key
                ),
            }
        }
    }
}

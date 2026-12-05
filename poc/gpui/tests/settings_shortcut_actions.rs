use astradock_gpui_prototype::{
    config::{self, MonitorProfile, Settings, SlotBinding},
    settings::{
        model::SlotIconMode, ConfigSource, DirectoryConfigSource, ParamValue, SettingsSession,
    },
};

fn fixture() -> (tempfile::TempDir, DirectoryConfigSource, SettingsSession) {
    let dir = tempfile::tempdir().unwrap();
    let profile = MonitorProfile {
        id: "MON-A".into(),
        enabled: true,
        slot_count: 3,
        shortcuts: vec![
            SlotBinding {
                id: "one".into(),
                slot: 0,
                name: "First".into(),
                source: "https://one.example/".into(),
                kind: "url".into(),
                user_icon_override: Some("C:/fixtures/saved.png".into()),
                ..Default::default()
            },
            SlotBinding {
                id: "three".into(),
                slot: 2,
                name: "Third".into(),
                source: "https://three.example/".into(),
                kind: "url".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let mut settings = Settings {
        monitors: vec![
            profile,
            MonitorProfile {
                id: "MON-B".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    settings.monitors[0].layout.icon_order = Some(vec!["i3".into(), "i1".into(), "i2".into()]);
    config::save_to_dir(dir.path(), &settings).unwrap();
    let source = DirectoryConfigSource::new(dir.path(), Some("MON-A".into()));
    let session = SettingsSession::open(
        &source,
        &["MON-A".into(), "MON-B".into()],
        Some("MON-A"),
        None,
    );
    (dir, source, session)
}

#[test]
fn deleting_a_reordered_slot_remaps_visual_order_and_discards_reused_draft_keys() {
    let (_dir, _source, mut session) = fixture();
    session.select_slot(Some(0));
    session.set_draft("slot-0-name", "Deleted");
    session.set_draft("slot-2-name", "Old numeric position");
    session.set_draft("hotkey", "Ctrl+Alt+D");
    session.delete_slot(0).unwrap();

    assert_eq!(session.display_order(), vec![1, 0]);
    assert_eq!(session.selected_slot(), Some(0));
    assert_eq!(session.profile().shortcuts[0].id, "three");
    assert!(session.draft("slot-0-name").is_none());
    assert!(session.draft("slot-2-name").is_none());
    assert_eq!(session.draft("hotkey"), Some("Ctrl+Alt+D"));
}

#[test]
fn cancelled_icon_choice_is_previewed_without_a_write() {
    let (_dir, source, session) = fixture();
    let before = source.load().settings;
    let mut draft = session.begin_slot_icon_draft(0).unwrap();
    draft.choose_image("C:/fixtures/new.png").unwrap();
    let preview = session.preview_slot_icon_draft(&draft).unwrap();
    assert_eq!(
        preview.shortcuts[0].user_icon_override.as_deref(),
        Some("C:/fixtures/new.png")
    );
    draft.reset();
    assert!(
        session.preview_slot_icon_draft(&draft).unwrap().shortcuts[0]
            .user_icon_override
            .is_none()
    );
    drop(draft);
    assert_eq!(source.load().settings, before);
    assert_eq!(
        session.profile().shortcuts[0].user_icon_override.as_deref(),
        Some("C:/fixtures/saved.png")
    );
}

#[test]
fn saving_text_and_returning_to_image_preserves_custom_image_and_other_drafts() {
    let (_dir, source, mut session) = fixture();
    let other_screen = source.load().settings.profile("MON-B").unwrap().clone();
    session
        .set_param("baseSize", ParamValue::Number(0.8))
        .unwrap();
    session
        .set_slot_text_appearance(2, "Pending", "#FFF", "#123")
        .unwrap();
    let mut draft = session.begin_slot_icon_draft(0).unwrap();
    draft.choose_image("C:/fixtures/new.png").unwrap();
    draft.mode = SlotIconMode::Text;
    draft.text = "新文字".into();
    draft.foreground = "rgba(255, 0, 0, 0.5)".into();
    draft.background = "#39A8".into();
    let preview = session.preview_slot_icon_draft(&draft).unwrap();
    assert_eq!(preview.slot_appearance["i1"].foreground, "#FF000080");
    draft.mode = SlotIconMode::Image;
    assert!(!session
        .preview_slot_icon_draft(&draft)
        .unwrap()
        .slot_appearance
        .contains_key("i1"));
    draft.mode = SlotIconMode::Text;
    session.save_slot_icon_draft(&draft, &source).unwrap();

    let saved = source.load().settings;
    let profile = saved.profile("MON-A").unwrap();
    assert_eq!(
        profile.shortcuts[0].user_icon_override.as_deref(),
        Some("C:/fixtures/new.png")
    );
    assert_eq!(profile.slot_appearance["i1"].text, "新文字");
    assert_eq!(profile.slot_appearance["i1"].background, "#3399AA88");
    assert!(!profile.slot_appearance.contains_key("i3"));
    assert!(!profile.params.contains_key("baseSize"));
    assert_eq!(*saved.profile("MON-B").unwrap(), other_screen);
    assert_eq!(session.profile().slot_appearance["i3"].text, "Pending");
    assert_eq!(session.profile().params["baseSize"], 0.8);

    let mut draft = session.begin_slot_icon_draft(0).unwrap();
    draft.mode = SlotIconMode::Image;
    session.save_slot_icon_draft(&draft, &source).unwrap();
    let saved = source.load().settings;
    let profile = saved.profile("MON-A").unwrap();
    assert_eq!(
        profile.shortcuts[0].user_icon_override.as_deref(),
        Some("C:/fixtures/new.png")
    );
    assert!(!profile.slot_appearance.contains_key("i1"));
}

#[test]
fn stale_icon_draft_cannot_overwrite_a_replaced_binding() {
    let (_dir, source, mut session) = fixture();
    let mut draft = session.begin_slot_icon_draft(0).unwrap();
    draft.choose_image("C:/fixtures/new.png").unwrap();
    let mut external = source.load().settings;
    let binding = &mut external.profile_mut("MON-A").unwrap().shortcuts[0];
    binding.id = "replacement".into();
    binding.source = "https://replacement.example/".into();
    source.save(&external).unwrap();

    assert!(session.save_slot_icon_draft(&draft, &source).is_err());
    let latest = source.load().settings;
    assert_eq!(
        latest.profile("MON-A").unwrap().shortcuts[0].id,
        "replacement"
    );
    assert_eq!(
        latest.profile("MON-A").unwrap().shortcuts[0]
            .user_icon_override
            .as_deref(),
        Some("C:/fixtures/saved.png")
    );
}

struct RejectSave<'a>(&'a DirectoryConfigSource);

impl ConfigSource for RejectSave<'_> {
    fn load(&self) -> config::LoadOutcome {
        self.0.load()
    }
    fn save(&self, _: &Settings) -> Result<(), String> {
        Err("模拟写入失败".into())
    }
    fn location(&self) -> String {
        self.0.location()
    }
}

#[test]
fn failed_delete_and_failed_icon_save_keep_the_form_and_disk_intact() {
    let (_dir, source, mut session) = fixture();
    let before = source.load().settings;
    session.select_slot(Some(0));
    session.set_draft("slot-0-name", "Pending");
    let mut draft = session.begin_slot_icon_draft(0).unwrap();
    draft.choose_image("C:/fixtures/new.png").unwrap();
    assert!(session
        .delete_slot_and_save(0, &RejectSave(&source))
        .is_err());
    assert!(session
        .save_slot_icon_draft(&draft, &RejectSave(&source))
        .is_err());
    assert_eq!(source.load().settings, before);
    assert_eq!(session.display_order(), vec![2, 0, 1]);
    assert_eq!(session.draft("slot-0-name"), Some("Pending"));
    assert_eq!(session.selected_slot(), Some(0));
    assert_eq!(
        session.profile().shortcuts[0].user_icon_override.as_deref(),
        Some("C:/fixtures/saved.png")
    );

    session.delete_slot_and_save(1, &source).unwrap();
    let saved = source.load().settings;
    assert_eq!(saved.profile("MON-A").unwrap().slot_count, 2);
    assert_eq!(
        saved.profile("MON-A").unwrap().layout.icon_order.as_deref(),
        Some(&["i2".into(), "i1".into()][..])
    );
    assert_eq!(session.draft("slot-0-name"), Some("Pending"));
}

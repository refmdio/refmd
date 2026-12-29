use super::*;

const JOURNAL: &str = "\
## 2026-12-07

- 10:31 Newest #仕事 https://example.com
- 09:12 Earlier ![img](./attachments/pic.png)

## 2026-12-05

- 18:40 Older #仕事/設計 #work `code`
  - [x] Done step
  - [ ] Next step
";

fn today() -> i64 {
    clock::days("2026-12-07").unwrap()
}

#[test]
fn entries_index_cjk_and_nested_tags_with_numeric_ids() {
    let (v, idx) = data_with_meta(JOURNAL, &State::default(), &Meta::default(), today(), "ja");
    assert_eq!(v["heatmap"].as_array().unwrap().len(), WEEKS as usize);
    assert_eq!(
        v["heatmap_months"].as_array().unwrap().len(),
        WEEKS as usize
    );
    assert!(idx.tree_tags.iter().any(|t| t == "仕事"));
    assert!(idx.tree_tags.iter().any(|t| t == "仕事/設計"));
    assert_eq!(v["tag_tree"][0]["index"], 0);
}

#[test]
fn collapsible_and_pinned_tag_tree_hides_descendants_when_collapsed() {
    let mut state = State::default();
    state.collapsed_tags.insert("仕事".into());
    let mut meta = Meta::default();
    meta.pinned_tags.insert("work".into());

    let (v, idx) = data_with_meta(JOURNAL, &state, &meta, today(), "ja");
    assert!(idx.tree_tags.iter().any(|t| t == "仕事"));
    assert!(!idx.tree_tags.iter().any(|t| t == "仕事/設計"));
    assert_eq!(idx.pinned_tags, vec!["work".to_owned()]);
    assert_eq!(v["pinned_tags"].as_array().unwrap().len(), 1);
}

#[test]
fn untagged_filter_and_chat_self_alignment_work() {
    let state = State {
        content_type: ContentType::Untagged,
        ..State::default()
    };
    let (v, _) = data_with_meta(JOURNAL, &state, &Meta::default(), today(), "en");
    assert_eq!(v["shown"], 1);
    assert_eq!(v["entries"][0]["time"], "09:12");

    let chat_state = State {
        layout: Layout::Chat,
        ..State::default()
    };
    let (c, _) = data_with_meta(JOURNAL, &chat_state, &Meta::default(), today(), "en");
    // Single-user chat entries right-align as self.
    assert_eq!(c["entries"][0]["is_self"], true);
}

#[test]
fn content_type_filter_is_localized_and_chat_sort_flips_cleanly() {
    let state = State {
        content_type: ContentType::Links,
        ..State::default()
    };
    let (v, _) = data_with_meta(JOURNAL, &state, &Meta::default(), today(), "ja");
    assert_eq!(v["filter"], "リンク付き");

    let chat_default = State {
        layout: Layout::Chat,
        sort_asc: false,
        ..State::default()
    };
    let (c1, _) = data_with_meta(JOURNAL, &chat_default, &Meta::default(), today(), "en");
    let chat_flipped = State {
        layout: Layout::Chat,
        sort_asc: true,
        ..State::default()
    };
    let (c2, _) = data_with_meta(JOURNAL, &chat_flipped, &Meta::default(), today(), "en");
    assert_ne!(c1["entries"][0]["id"], c2["entries"][0]["id"]);
}

#[test]
fn masonry_gallery_balances_columns_and_calendar_includes_previews() {
    let gallery_state = State {
        layout: Layout::Gallery,
        ..State::default()
    };
    let (g, _) = data_with_meta(JOURNAL, &gallery_state, &Meta::default(), today(), "en");
    let cols = g["gallery_cols"].as_array().unwrap();
    assert_eq!(cols.len(), 3);
    let total_cards: usize = cols.iter().map(|c| c.as_array().unwrap().len()).sum();
    assert_eq!(total_cards, 3);

    let cal_state = State {
        layout: Layout::Calendar,
        ..State::default()
    };
    let (cal, _) = data_with_meta(JOURNAL, &cal_state, &Meta::default(), today(), "en");
    let weeks = cal["weeks"].as_array().unwrap();
    let dec7 = weeks
        .iter()
        .flat_map(|w| w.as_array().unwrap())
        .find(|d| d["date"] == "2026-12-07")
        .unwrap();
    assert_eq!(dec7["count"], 2);
    assert_eq!(dec7["previews"].as_array().unwrap().len(), 2);
}

#[test]
fn review_stage_tracks_scopes_progress_and_hides_composer() {
    let state = State {
        tab: Tab::Review,
        review_scope: ReviewScope::OnThisDay,
        ..State::default()
    };
    let (v, _) = data_with_meta(JOURNAL, &state, &Meta::default(), today(), "en");
    assert_eq!(v["show_composer"], false);
    assert_eq!(v["review"]["total"], 2);
    assert_eq!(v["review"]["pos"], 1);
    assert_eq!(v["review"]["progress_pct"], 50);
}

#[test]
fn long_entries_collapse_and_task_progress_is_computed() {
    let long = "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6\nLine 7";
    let (is_long, preview) = collapse_entry_text(long);
    assert!(is_long);
    assert!(preview.ends_with('…'));
    assert!(!preview.contains("Line 7"));

    // Closing fence on line 6 must stay on its own line (never "```…").
    let closed_on_6 = "#command\nCPU\n\n```bash\nvmstat 1 5\n```\nmore";
    let (is_long, preview) = collapse_entry_text(closed_on_6);
    assert!(is_long);
    assert!(preview.ends_with("\n```\n…"), "got: {preview:?}");

    // Truncated tilde/4-backtick fences and display math close cleanly.
    let tilde = "a\n~~~sh\necho 1\necho 2\necho 3\necho 4\necho 5\n~~~";
    let (_, preview) = collapse_entry_text(tilde);
    assert!(preview.ends_with("\n~~~\n…"), "got: {preview:?}");

    let quad = "a\n````md\n```rs\nfn main() {}\n```\nmore\nextra\n````";
    let (_, preview) = collapse_entry_text(quad);
    assert!(preview.ends_with("\n````\n…"), "got: {preview:?}");

    let math = "a\n$$\nx = 1\ny = 2\nz = 3\nw = 4\nv = 5\n$$";
    let (_, preview) = collapse_entry_text(math);
    assert!(preview.ends_with("\n$$\n…"), "got: {preview:?}");

    let (v, _) = data_with_meta(JOURNAL, &State::default(), &Meta::default(), today(), "en");
    let older = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["time"] == "18:40")
        .unwrap();
    assert_eq!(older["task_progress"], "1/2");
}

#[test]
fn trash_round_trips_replies_pinned_tags_and_reply_pairs_use_safe_indices() {
    let mut meta = Meta::default();
    meta.pinned_tags.insert("仕事".into());
    let days = entries::parse(JOURNAL);
    let first_id = days[0].entries[0].id.clone();
    meta.replies.insert(
        first_id.clone(),
        vec![Reply {
            id: "r-1".into(),
            author: Some("Alice".into()),
            date: "2026-12-07".into(),
            time: "11:00".into(),
            text: "Nice".into(),
        }],
    );
    let (_, idx) = data_with_meta(JOURNAL, &State::default(), &meta, today(), "en");
    assert_eq!(idx.reply_pairs, vec![(first_id, "r-1".to_owned())]);

    meta.trashed.push(TrashedEntry {
        id: "t1".into(),
        date: "2026-12-06".into(),
        time: "08:00".into(),
        text: "Deleted memo".into(),
        author: Some("Alice".into()),
        replies: vec![Reply {
            id: "r-1".into(),
            author: Some("Bob".into()),
            date: "2026-12-06".into(),
            time: "09:00".into(),
            text: "Reply".into(),
        }],
        deleted_at: "2026-12-07 12:00".into(),
    });
    assert_eq!(Meta::from_json(&meta.to_json()), meta);
}

#[test]
fn strip_first_markdown_image_avoids_gallery_duplication_with_multibyte_text() {
    assert_eq!(
        strip_first_markdown_image("![写真](./attachments/a.png)"),
        ""
    );
    assert_eq!(
        strip_first_markdown_image("メモ ![写真](./attachments/a.png)\n本文"),
        "メモ\n本文"
    );
    assert_eq!(
        strip_first_markdown_image("![a](1.png) ![b](2.png)"),
        "![b](2.png)"
    );
}

#[test]
fn pinned_entries_do_not_duplicate_date_headers_and_heatmap_summary_is_localized() {
    let multi = "\
## 2026-12-07

- 10:31 Today first
- 09:00 Today second

## 2026-12-05

- 18:40 Old pinned
- 12:00 Old normal
";
    let days = entries::parse(multi);
    let pinned_id = days[1].entries[0].id.clone();
    let mut meta = Meta::default();
    meta.pinned.insert(pinned_id);

    let (v, _) = data_with_meta(multi, &State::default(), &meta, today(), "en");
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries[0]["pinned"], true);
    assert_eq!(entries[0]["show_pinned_header"], true);
    assert_eq!(entries[0]["show_date_header"], false);
    let dec5_headers: Vec<&Value> = entries
        .iter()
        .filter(|e| e["date"] == "2026-12-05" && e["show_date_header"] == true)
        .collect();
    assert_eq!(dec5_headers.len(), 1);
    assert_eq!(dec5_headers[0]["date_count"], 1);
    assert_eq!(v["heatmap_summary"], "4 in 15w");

    let (vj, _) = data_with_meta(multi, &State::default(), &meta, today(), "ja");
    assert_eq!(vj["heatmap_summary"], "直近15週: 4件");
}

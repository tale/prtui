use prtui_github::{parse_files, parse_meta};
use prtui_tui::app::action::{Action, Motion, Threads};
use prtui_tui::app::draft::{Parent, Side, Sync};
use prtui_tui::app::editor::CommentEditor;
use prtui_tui::app::effect::{Effect, Message as AppMessage};
use prtui_tui::app::input::{DispatchResult, InputRouter};
use prtui_tui::app::keymap::{Keymap, Resolution};
use prtui_tui::app::link::{Errand, Link};
use prtui_tui::app::mode::Mode;
use prtui_tui::app::review::{Failure, Request, ReviewEvent, Sent};
use prtui_tui::app::search::Match;
use prtui_tui::app::{App, Card, Pane, Tab, Target};
use prtui_tui::layout::Layout;
use prtui_tui::renderer::{Schemes, Theme};
use ratatui::layout::Rect;
use std::fmt::Write;
use termina::event::{KeyCode, KeyEvent, Modifiers};

/// The frame every test renders at. Layout has to be computed from the same
/// size the last frame used, since that is what the cursor still addresses.
const FRAME: Rect = Rect {
    x: 0,
    y: 0,
    width: 120,
    height: 30,
};

fn layout_of(app: &App) -> Layout {
    Layout::compute(FRAME, app.view())
}

/// One key through the router, laid out the way the event loop lays it out.
/// The router is threaded in because half-typed commands — a count prefix, a
/// pending `g` — live in it across keys.
fn send(
    input: &mut InputRouter,
    app: &mut App,
    event: KeyEvent,
) -> DispatchResult {
    let layout = layout_of(app);
    input.dispatch_key(app, event, &layout)
}

fn paste(input: &mut InputRouter, app: &mut App, text: &str) -> DispatchResult {
    let layout = layout_of(app);
    input.dispatch_paste(app, text, &layout)
}

fn act(app: &mut App, action: &Action) {
    let layout = layout_of(app);
    app.apply(action, &layout);
}

fn focus_pane(app: &mut App, pane: Pane) {
    let action = match pane {
        Pane::Files => Action::FocusFiles,
        Pane::Diff => Action::FocusDiff,
    };
    act(app, &action);
}

fn select_file(app: &mut App, target: usize) {
    for _ in 0..app.view().files.len() {
        if app.view().selected_file == target {
            return;
        }
        act(app, &Action::NextFile(1));
    }

    panic!("file {target} is not in the tree");
}

fn move_to(app: &mut App, target: usize) {
    focus_pane(app, Pane::Diff);
    act(app, &Action::Move(Motion::Top));

    let limit = layout_of(app).rows.len() + app.diff_len();
    for _ in 0..limit {
        if app.view().cursor == target && app.view().focused_card.is_none() {
            return;
        }
        act(app, &Action::Move(Motion::Down(1)));
    }

    panic!("diff row {target} is not reachable");
}

fn replace_threads(app: &mut App, mut threads: Vec<prtui_core::ReviewThread>) {
    for thread in &mut threads {
        if let Some(first) = thread.comments.first_mut() {
            first.is_pending = false;
        }
    }

    let view = app.view();
    let pr = view.pr.cloned().unwrap_or_default();
    let discussion = view.discussion.to_vec();
    let events = view.events().to_vec();
    let viewed = view
        .files
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            app.tree_row(*index).is_some_and(|row| row.is_viewed)
        })
        .map(|(_, file)| file.path.clone())
        .collect();

    app.set_meta(prtui_core::Meta {
        pr,
        threads,
        discussion,
        reviews: Vec::new(),
        events,
        pending_review: None,
        viewed,
    });
}

fn set_threads_for_path(
    app: &mut App,
    path: &str,
    threads: Vec<prtui_core::ReviewThread>,
) {
    let mut all: Vec<_> = app
        .view()
        .threads_by_path
        .values()
        .flatten()
        .filter(|thread| &*thread.path != path)
        .cloned()
        .collect();
    all.extend(threads);
    replace_threads(app, all);
}

fn replace_prompt(app: &mut App, text: &str) {
    let current = {
        let view = app.view();
        view.composer
            .map(|composer| composer.editor.text())
            .or_else(|| {
                view.submission.map(|submission| submission.editor.text())
            })
            .expect("an editor is open")
    };

    for _ in current.chars() {
        let layout = layout_of(app);
        assert!(app.type_key(
            KeyEvent::new(KeyCode::Backspace, Modifiers::NONE),
            &layout,
        ));
    }

    let layout = layout_of(app);
    assert!(app.type_text(text, &layout));
}

fn found(app: &App) -> Vec<prtui_tui::app::search::Match> {
    app.search_matches(&layout_of(app))
}

fn summary(app: &App) -> (usize, usize) {
    app.search_summary(&layout_of(app))
}

/// The fixture's threads in wire order. The app files them by path, so a test
/// that wants one as a template reaches for the fixture rather than the app.
fn fixture_threads() -> Vec<prtui_core::ReviewThread> {
    parse_meta(include_bytes!("fixtures/meta.json"))
        .unwrap()
        .threads
}

/// Unresolved threads on the first `count` new-side lines of file `index`.
fn threads_in_file(
    app: &App,
    index: usize,
    count: usize,
) -> Vec<prtui_core::ReviewThread> {
    let file = &app.view().files[index];
    let template = fixture_threads().remove(0);

    file.lines
        .iter()
        .filter(|line| line.new_line.is_some())
        .take(count)
        .enumerate()
        .map(|(position, line)| prtui_core::ReviewThread {
            id: format!("thread-{index}-{position}").into(),
            path: file.path.clone(),
            line: line.new_line,
            original_line: None,
            is_resolved: false,
            is_outdated: false,
            ..template.clone()
        })
        .collect()
}

fn take_requests(app: &mut App) -> Vec<Request> {
    app.take_effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Request(request) => Some(request),
            _ => None,
        })
        .collect()
}

fn focused_thread(app: &App) -> Option<&str> {
    app.view()
        .focused_card
        .and_then(Card::thread)
        .map(|id| &**id)
}

/// Answers every draft request the way GitHub would.
///
/// Drafts are written straight through now, so a test that wants the state
/// after a save has to let the round trip finish rather than staging it.
fn settle(app: &mut App) {
    for _ in 0..8 {
        let requests = take_requests(app);
        if requests.is_empty() {
            return;
        }

        for request in requests {
            match request {
                Request::AddThread { draft, .. } => {
                    app.finish(Ok(Sent::ThreadAdded {
                        draft,
                        review: "PRR_1".into(),
                        comment: format!("PRRC_{draft}").into(),
                    }));
                }
                Request::UpdateComment { draft, .. } => {
                    app.finish(Ok(Sent::CommentUpdated(draft)));
                }
                Request::DeleteComment { draft, .. } => {
                    app.finish(Ok(Sent::CommentDeleted(draft)));
                }
                other => panic!("unexpected request {other:?}"),
            }
        }
    }

    panic!("draft requests never settled");
}

fn load() -> App {
    let mut app = App::new();
    app.set_files(parse_files(include_bytes!("fixtures/files.json")).unwrap());
    app.set_meta(parse_meta(include_bytes!("fixtures/meta.json")).unwrap());
    focus_pane(&mut app, Pane::Diff);

    // The first fixture file is only 8 rows; motions need room to breathe.
    let selected = app
        .view()
        .files
        .iter()
        .enumerate()
        .max_by_key(|(_, f)| f.lines.len())
        .map(|(i, _)| i)
        .unwrap();
    select_file(&mut app, selected);
    app
}

/// Row 0 of any diff is a hunk header, which is deliberately not commentable.
fn park_on_code(app: &mut App) {
    let row = app.view().files[app.view().selected_file]
        .lines
        .iter()
        .position(|l| l.kind != prtui_core::LineKind::Hunk)
        .unwrap();
    move_to(app, row);
}

fn park_on_unresolved_thread(app: &mut App) -> prtui_core::ReviewThread {
    let thread = fixture_threads()
        .into_iter()
        .find(|thread| !thread.is_resolved)
        .unwrap();
    let selected = app
        .view()
        .files
        .iter()
        .position(|file| file.path == thread.path)
        .unwrap();
    select_file(app, selected);
    let row = app.view().files[app.view().selected_file]
        .lines
        .iter()
        .position(|line| thread.anchors_to(line))
        .unwrap();
    move_to(app, row);
    thread
}

/// Swaps a synthetic patch in for the open file, for diff shapes the captured
/// fixture does not contain.
fn open_patch(app: &mut App, patch: &str) {
    let mut files = app.view().files.to_vec();
    files[app.view().selected_file] = file_from(patch).into();
    app.set_files(files);
}

fn file_from(patch: &str) -> prtui_core::ChangedFile {
    let page = serde_json::json!([[{
        "filename": "synthetic.go",
        "status": "modified",
        "additions": 1,
        "deletions": 2,
        "patch": patch,
    }]]);

    parse_files(&serde_json::to_vec(&page).unwrap())
        .unwrap()
        .remove(0)
}

/// Sets the verdict the open submit form carries. Reaching it by tab is a
/// separate concern, covered where the overlay's keys are.
fn choose(app: &mut App, event: ReviewEvent) {
    for _ in 0..3 {
        if app
            .view()
            .submission
            .is_some_and(|submission| submission.event == event)
        {
            return;
        }
        act(app, &Action::CycleEvent(1));
    }

    panic!("review event is not reachable");
}

fn press(app: &mut App, keys: &str) {
    let input = &mut InputRouter::default();
    for c in keys.chars() {
        send(input, app, KeyEvent::new(KeyCode::Char(c), Modifiers::NONE));
    }
}

#[test]
fn count_prefix_multiplies_a_motion() {
    let mut app = load();

    press(&mut app, "5j");
    assert_eq!(app.view().cursor, 5);

    press(&mut app, "12j");
    assert_eq!(app.view().cursor, 17);

    press(&mut app, "3k");
    assert_eq!(app.view().cursor, 14);

    // A count never walks off the end of the file.
    press(&mut app, "9999j");
    assert_eq!(app.view().cursor, app.diff_len() - 1);

    // Arbitrarily long terminal input is clamped instead of overflowing.
    move_to(&mut app, 0);
    let huge_count = format!("{}j", "9".repeat(100));
    press(&mut app, &huge_count);
    assert_eq!(app.view().cursor, app.diff_len() - 1);
}

/// Types a `:` line and runs it, the way a reader would.
fn ex(app: &mut App, line: &str) {
    let input = &mut InputRouter::default();
    send(
        input,
        app,
        KeyEvent::new(KeyCode::Char(':'), Modifiers::NONE),
    );
    for c in line.chars() {
        send(input, app, KeyEvent::new(KeyCode::Char(c), Modifiers::NONE));
    }
    send(input, app, KeyEvent::new(KeyCode::Enter, Modifiers::NONE));
}

/// A count belongs to the keymap rather than to `j` and `k`, so every command
/// that repeats answers to one.
#[test]
fn a_count_repeats_the_command_it_precedes() {
    for (single, stepwise, counted) in [("]", "]]", "2]"), ("}", "}}", "2}")] {
        let [mut bare, mut one, mut many] = [load(), load(), load()];
        for app in [&mut bare, &mut one, &mut many] {
            let threads = threads_in_file(app, app.view().selected_file, 3);
            replace_threads(app, threads);
            select_file(app, 0);
        }

        press(&mut bare, single);
        press(&mut one, stepwise);
        press(&mut many, counted);

        assert_ne!(
            (bare.view().selected_file, bare.view().focused_card),
            (one.view().selected_file, one.view().focused_card),
            "{stepwise} goes further than {single}"
        );
        assert_eq!(
            one.view().selected_file,
            many.view().selected_file,
            "{counted}"
        );
        assert_eq!(one.view().cursor, many.view().cursor, "{counted}");
        assert_eq!(
            one.view().focused_card,
            many.view().focused_card,
            "{counted}"
        );
    }
}

/// `{n}G`, `{n}gg` and `:{n}` all name the line the gutter shows, which is the
/// new side of the diff rather than the row the renderer happens to put it on.
#[test]
fn a_line_number_lands_on_the_line_the_gutter_shows() {
    let mut app = load();
    let file = app.current_file().unwrap();
    let (row, number) = file
        .lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| Some((row, line.new_line?)))
        .nth(6)
        .expect("the fixture has numbered lines");

    ex(&mut app, &number.to_string());
    assert_eq!(app.view().cursor, row);

    move_to(&mut app, 0);
    press(&mut app, &format!("{number}G"));
    assert_eq!(app.view().cursor, row);

    move_to(&mut app, 0);
    press(&mut app, &format!("{number}gg"));
    assert_eq!(app.view().cursor, row);

    // Without a count both keys still mean the ends of the file.
    press(&mut app, "G");
    assert_eq!(app.view().cursor, app.diff_len() - 1);
    press(&mut app, "gg");
    assert_eq!(app.view().cursor, 0);
}

/// A line past the end of the patch has to land somewhere sane rather than
/// being refused.
#[test]
fn a_line_number_past_the_file_lands_on_its_last_row() {
    let mut app = load();

    ex(&mut app, "99999");
    assert_eq!(app.view().cursor, app.diff_len() - 1);
}

#[test]
fn the_command_line_can_be_left_without_running_anything() {
    let mut app = load();
    let mut input = InputRouter::default();

    press(&mut app, ":q");
    assert_eq!(app.view().mode, Mode::CommandLine);

    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Escape, Modifiers::NONE),
    );
    assert_eq!(app.view().mode, Mode::Normal);
    assert!(app.view().command_line.is_none());
    assert!(!app.should_quit());
}

/// The reference lists what normal mode binds, once each, and leaves prompt
/// keys and name-only commands to their status bar and `:`.
#[test]
fn the_reference_lists_each_normal_mode_command_under_one_chord() {
    use prtui_tui::app::keymap::Reference;

    let app = load();
    let reference = app.keymap().reference();

    let entries: Vec<(&str, &str)> = reference
        .iter()
        .filter_map(|line| match line {
            Reference::Entry { keys, name, .. } => Some((*name, keys.as_str())),
            Reference::Heading(_) => None,
        })
        .collect();

    let find = |name: &str| {
        entries
            .iter()
            .find(|(command, _)| *command == name)
            .map(|(_, keys)| *keys)
    };

    assert_eq!(find("move-down"), Some("j"));
    assert_eq!(find("quit"), Some("q"));
    assert_eq!(find("expand-file"), Some("E"));
    assert_eq!(find("help"), Some("?"));
    assert_eq!(find("history-prev"), None);
    assert_eq!(find("commit-comment"), None);
    assert_eq!(find("leave-card"), None);

    assert!(reference.contains(&Reference::Heading("respond")));
    assert!(!reference.contains(&Reference::Heading("prompt")));
}

/// The one errand a key left behind, which is what the event loop would carry
/// out.
fn errand(app: &mut App) -> Errand {
    let mut errands: Vec<Errand> = app
        .take_effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Errand(errand) => Some(errand),
            _ => None,
        })
        .collect();

    assert_eq!(errands.len(), 1, "expected exactly one errand");
    errands.remove(0)
}

#[test]
fn yanking_a_line_links_to_the_file_at_head() {
    let mut app = load();
    park_on_code(&mut app);

    let line = app.view().files[app.view().selected_file].lines
        [app.view().cursor]
        .new_line
        .expect("parked on a line that is at head");
    let path = app.view().files[app.view().selected_file].path.clone();

    press(&mut app, "y");

    assert_eq!(
        errand(&mut app),
        Errand::Copy(Link::Blob {
            commit: app.view().pr.as_ref().unwrap().head_oid.clone(),
            path,
            lines: Some((line, line)),
        })
    );
    assert_eq!(app.view().status, "yanked link");
}

/// A span links to the whole span, and the selection has done its job once it
/// has been copied.
#[test]
fn yanking_a_visual_span_links_every_line_and_drops_the_selection() {
    let mut app = load();
    park_on_code(&mut app);

    press(&mut app, "v2j");
    assert_eq!(app.view().mode, Mode::Visual);
    press(&mut app, "y");

    let Errand::Copy(Link::Blob { lines, .. }) = errand(&mut app) else {
        panic!("a yank copies");
    };
    let Some((start, end)) = lines else {
        panic!("a span names its lines");
    };
    assert_ne!(start, end, "a span names both ends");

    assert_eq!(app.view().mode, Mode::Normal);
    assert!(app.view().selection.is_none());
}

/// A conversation is addressed on the web by its own comment, not by the line
/// it hangs off.
#[test]
fn yanking_a_conversation_links_the_comment() {
    let mut app = load();
    let thread = park_on_unresolved_thread(&mut app);
    let reply_target = thread.comments[0]
        .reply_target
        .clone()
        .expect("the fixture's comments carry reply targets");

    press(&mut app, "j");
    assert!(
        app.view().focused_card.is_some(),
        "the card takes the focus"
    );

    press(&mut app, "y");
    assert_eq!(errand(&mut app), Errand::Copy(Link::Comment(reply_target)));
}

/// A blob page opened halfway through a review drops the reader out of it.
#[test]
fn gx_opens_the_comment_or_else_the_pull_request() {
    let mut app = load();

    park_on_code(&mut app);
    press(&mut app, "gx");
    assert_eq!(errand(&mut app), Errand::Open(Link::PullRequest));
    assert_eq!(app.view().status, "opening the pull request");

    let thread = park_on_unresolved_thread(&mut app);
    press(&mut app, "j");
    press(&mut app, "gx");
    let target = thread.comments[0].reply_target.clone().unwrap();
    assert_eq!(errand(&mut app), Errand::Open(Link::Comment(target)));
}

#[test]
fn enter_on_a_details_summary_opens_it_inside_the_thread() {
    let mut app = load();
    let mut thread = park_on_unresolved_thread(&mut app);
    thread.comments[0].body =
        "<details>\n<summary>Prompt</summary>\n\nhidden\n\n</details>".into();
    set_threads_for_path(&mut app, &thread.path, vec![thread.clone()]);

    press(&mut app, "j");
    let card = Card::Thread(thread.id.clone());
    let closed = layout_of(&app).rows.card_height(&card);
    press(&mut app, "j");

    send(&mut InputRouter::default(), &mut app, KeyCode::Enter.into());
    assert_eq!(layout_of(&app).rows.card_height(&card), closed + 1);
    assert!(app.view().is_card_open(&card));

    send(&mut InputRouter::default(), &mut app, KeyCode::Enter.into());
    assert_eq!(layout_of(&app).rows.card_height(&card), closed);
}

#[test]
fn yanking_inside_a_thread_links_the_comment_under_the_cursor() {
    let mut app = load();
    let mut thread = park_on_unresolved_thread(&mut app);
    let mut reply = thread.comments[0].clone();
    reply.reply_target = Some("reply-target".into());
    thread.comments.push(reply);
    set_threads_for_path(&mut app, &thread.path, vec![thread.clone()]);

    press(&mut app, "j");
    let card = Card::Thread(thread.id.clone());
    let height = layout_of(&app).rows.card_height(&card);
    for _ in 1..height {
        press(&mut app, "j");
    }

    press(&mut app, "y");
    assert_eq!(
        errand(&mut app),
        Errand::Copy(Link::Comment("reply-target".into()))
    );
}

/// `y` names what the cursor is on, so the pull request needs a chord of its
/// own once the cursor is in a file.
#[test]
fn gy_copies_the_pull_request_wherever_the_cursor_is() {
    let mut app = load();
    park_on_code(&mut app);

    press(&mut app, "gy");

    assert_eq!(errand(&mut app), Errand::Copy(Link::PullRequest));
    assert_eq!(app.view().status, "yanked pull request link");
}

/// A panel is a wall of text, and a wall of text you cannot search is a wall.
#[test]
fn the_reference_searches_and_steps_its_hits() {
    let mut app = load();
    press(&mut app, "?");

    let mut input = InputRouter::default();
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('/'), Modifiers::NONE),
    );
    assert_eq!(app.view().mode, Mode::Search);
    paste(&mut input, &mut app, "comment");
    send(&mut input, &mut app, KeyCode::Enter.into());

    // Accepting hands the reader back to the panel, not to the diff.
    assert_eq!(app.view().mode, Mode::Help);

    let hits = app.overlay_matches(&layout_of(&app));
    assert!(hits.len() > 1, "the reference names comment more than once");
    assert_eq!(app.overlay_match_row(&layout_of(&app)), Some(hits[0]));

    press(&mut app, "n");
    assert_eq!(app.overlay_match_row(&layout_of(&app)), Some(hits[1]));
    press(&mut app, "N");
    assert_eq!(app.overlay_match_row(&layout_of(&app)), Some(hits[0]));

    // Both ends wrap, the way the diff's search does.
    press(&mut app, "N");
    assert_eq!(
        app.overlay_match_row(&layout_of(&app)),
        hits.last().copied()
    );
}

/// The panel has to scroll to a hit that is past the bottom of it, or the count
/// in the bar names a line nobody can see.
#[test]
fn searching_a_panel_scrolls_the_hit_into_it() {
    let mut app = load();
    press(&mut app, "?");

    let mut input = InputRouter::default();
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('/'), Modifiers::NONE),
    );
    paste(&mut input, &mut app, "yank-pull-request");
    send(&mut input, &mut app, KeyCode::Enter.into());

    let layout = layout_of(&app);
    let row = app
        .overlay_match_row(&layout)
        .expect("the reference lists it");
    assert!(
        row >= layout.overlay_viewport(),
        "the hit is past the first screen"
    );
    assert!(app.view().overlay.scroll <= row);
    assert!(row < app.view().overlay.scroll + layout.overlay_viewport());
    assert_eq!(app.search_summary(&layout), (1, 1));
}

/// Cancelling puts the panel back where the reader left it rather than where
/// the search wandered to.
#[test]
fn cancelling_a_panel_search_restores_the_scroll() {
    let mut app = load();
    press(&mut app, "?");
    press(&mut app, "5j");
    let overlay = app.view().overlay;

    let mut input = InputRouter::default();
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('/'), Modifiers::NONE),
    );
    paste(&mut input, &mut app, "comment");
    send(&mut input, &mut app, KeyCode::Escape.into());

    assert_eq!(app.view().mode, Mode::Help);
    assert_eq!(app.view().overlay, overlay);
    assert!(app.view().search.is_none());
}

/// A search inside a panel must not disturb the review underneath it.
#[test]
fn a_panel_search_leaves_the_diff_alone() {
    let mut app = load();
    press(&mut app, "6j");
    let (cursor, scroll, pane) =
        (app.view().cursor, app.view().diff_scroll, app.view().pane);

    press(&mut app, "?");
    let mut input = InputRouter::default();
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('/'), Modifiers::NONE),
    );
    paste(&mut input, &mut app, "comment");
    send(&mut input, &mut app, KeyCode::Enter.into());
    press(&mut app, "q");

    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!(
        (app.view().cursor, app.view().diff_scroll, app.view().pane),
        (cursor, scroll, pane)
    );
}

#[test]
fn the_reference_opens_scrolls_and_closes() {
    let mut app = load();

    press(&mut app, "?");
    assert_eq!(app.view().mode, Mode::Help);
    assert_eq!(app.view().overlay.index, 0);

    press(&mut app, "5j");
    assert_eq!(app.view().overlay.index, 5);
    press(&mut app, "2k");
    assert_eq!(app.view().overlay.index, 3);
    press(&mut app, "gg");
    assert_eq!(app.view().overlay.index, 0);

    // The reference is longer than the box it is read in.
    press(&mut app, "G");
    assert!(app.view().overlay.scroll > 0);

    press(&mut app, "q");
    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!(app.view().overlay.index, 0);
    assert_eq!(app.view().overlay.scroll, 0);
    assert!(!app.should_quit());
}

/// Hidden lines open from `↵` and the whole file from `E`, so `z` is not a
/// prefix any more and waits for nothing.
#[test]
fn e_expands_the_file_and_z_starts_a_fold() {
    let keymap = &mut Keymap::default();
    let press = |keymap: &mut Keymap, c: char| {
        keymap.resolve(
            Mode::Normal,
            KeyEvent::new(KeyCode::Char(c), Modifiers::NONE),
        )
    };

    assert_eq!(press(keymap, 'E'), Resolution::Action(Action::ExpandFile));
    assert_eq!(press(keymap, 'z'), Resolution::Pending);
    assert_eq!(press(keymap, 'a'), Resolution::Action(Action::ToggleFold));

    // A lone `g` waits for its second key, and an unbound one drops the chord.
    assert_eq!(press(keymap, 'g'), Resolution::Pending);
    assert_eq!(keymap.pending_hint(), "g");
    assert_eq!(press(keymap, 'q'), Resolution::Unbound);
    assert!(keymap.pending_hint().is_empty());
}

#[test]
fn visual_selection_grows_from_its_anchor() {
    let mut app = load();

    press(&mut app, "3j");
    press(&mut app, "V");
    assert_eq!(app.view().mode, Mode::Visual);

    press(&mut app, "4j");
    let selection = app.view().selection.unwrap();
    assert_eq!(selection.anchor, 3);
    assert_eq!(selection.head, 7);
    assert_eq!(selection.row_count(), 5);

    // Extending upward past the anchor keeps the range inclusive and ordered.
    press(&mut app, "6k");
    let selection = app.view().selection.unwrap();
    assert_eq!(*selection.range().start(), 1);
    assert_eq!(*selection.range().end(), 3);
}

#[test]
fn normal_movement_visits_threads_between_source_lines() {
    let mut app = load();
    let first = park_on_unresolved_thread(&mut app);
    let mut second = first.clone();
    second.id = "second-thread".into();
    set_threads_for_path(
        &mut app,
        &first.path,
        vec![first.clone(), second.clone()],
    );
    press(&mut app, "zM");
    let anchor = app.view().cursor;

    press(&mut app, "j");
    assert_eq!(app.view().cursor, anchor);
    assert_eq!(focused_thread(&app), Some(&*first.id));

    press(&mut app, "j");
    assert_eq!(app.view().cursor, anchor);
    assert_eq!(focused_thread(&app), Some(&*second.id));

    press(&mut app, "j");
    assert_eq!(app.view().cursor, anchor + 1);
    assert!(app.view().focused_card.is_none());

    press(&mut app, "k");
    assert_eq!(app.view().cursor, anchor);
    assert_eq!(focused_thread(&app), Some(&*second.id));
}

fn park_on_open_and_resolved_threads(app: &mut App) -> (Card, Card) {
    let open = park_on_unresolved_thread(app);
    let mut resolved = open.clone();
    resolved.id = "resolved-thread".into();
    resolved.is_resolved = true;
    set_threads_for_path(app, &open.path, vec![open.clone(), resolved.clone()]);

    (Card::Thread(open.id), Card::Thread(resolved.id))
}

#[test]
fn threads_fold_by_state_until_toggled() {
    let mut app = load();
    let (open, resolved) = park_on_open_and_resolved_threads(&mut app);
    assert!(app.view().is_card_open(&open));
    assert!(!app.view().is_card_open(&resolved));

    press(&mut app, "j");
    let mut input = InputRouter::default();
    send(&mut input, &mut app, KeyCode::Enter.into());
    assert!(!app.view().is_card_open(&open));

    press(&mut app, "za");
    assert!(app.view().is_card_open(&open));

    press(&mut app, "zc");
    press(&mut app, "R");
    assert!(app.view().is_card_open(&open), "resolving resets the fold");
}

#[test]
fn fold_all_covers_every_thread_in_the_file() {
    let mut app = load();
    let (open, resolved) = park_on_open_and_resolved_threads(&mut app);

    press(&mut app, "zM");
    assert!(!app.view().is_card_open(&open));
    assert!(!app.view().is_card_open(&resolved));

    press(&mut app, "zR");
    assert!(app.view().is_card_open(&open));
    assert!(app.view().is_card_open(&resolved));
}

#[test]
fn movement_walks_every_line_of_an_expanded_thread() {
    let mut app = load();
    let mut thread = park_on_unresolved_thread(&mut app);
    thread.comments[0].body =
        (1..=40).fold(String::new(), |mut body, index| {
            let _ = writeln!(body, "line {index}\n");
            body
        });
    set_threads_for_path(&mut app, &thread.path, vec![thread.clone()]);
    let anchor = app.view().cursor;
    let card = Card::Thread(thread.id.clone());

    press(&mut app, "j");
    let height = layout_of(&app).rows.card_height(&card);
    assert!(height > 40, "the whole conversation is drawn");

    for line in 1..height {
        press(&mut app, "j");
        assert_eq!(app.view().card_line, line);
        assert_eq!(focused_thread(&app), Some(&*thread.id));
    }

    press(&mut app, "j");
    assert_eq!(app.view().cursor, anchor + 1);
    assert!(app.view().focused_card.is_none());
    assert!(app.view().is_card_open(&card));

    press(&mut app, "k");
    assert_eq!(focused_thread(&app), Some(&*thread.id));
    assert_eq!(app.view().card_line, height - 1);
}

#[test]
fn escape_returns_from_a_thread_to_its_source_line() {
    let mut app = load();
    park_on_unresolved_thread(&mut app);
    press(&mut app, "j");
    let source_row = app.view().cursor;

    let mut input = InputRouter::default();
    assert_eq!(
        send(&mut input, &mut app, KeyCode::Escape.into()),
        DispatchResult::Applied(Action::Escape)
    );
    assert_eq!(app.view().cursor, source_row);
    assert!(app.view().focused_card.is_none());
    assert!(!app.should_quit());
}

#[test]
fn visual_movement_remains_source_line_only() {
    let mut app = load();
    park_on_unresolved_thread(&mut app);
    let anchor = app.view().cursor;

    press(&mut app, "Vj");

    assert_eq!(app.view().cursor, anchor + 1);
    assert!(app.view().focused_card.is_none());
}

#[test]
fn leaving_visual_clears_the_selection() {
    let mut app = load();
    press(&mut app, "V");
    assert!(app.view().selection.is_some());

    press(&mut app, "V");
    assert_eq!(app.view().mode, Mode::Normal);
    assert!(app.view().selection.is_none());
}

#[test]
fn commenting_a_selection_produces_one_multiline_draft() {
    let mut app = load();

    // Park on a real added line so the anchor resolves to the new side.
    let added = app.view().files[app.view().selected_file]
        .lines
        .iter()
        .position(|l| l.kind == prtui_core::LineKind::Added)
        .unwrap();
    move_to(&mut app, added);

    press(&mut app, "V");
    press(&mut app, "2j");
    press(&mut app, "c");
    assert_eq!(app.view().mode, Mode::Insert);
    assert!(app.view().composer.is_some());

    replace_prompt(&mut app, "this allocates on every call");

    act(&mut app, &Action::CommitComment);

    assert_eq!(app.view().mode, Mode::Normal);
    assert!(app.view().selection.is_none());
    assert_eq!(app.view().drafts.len(), 1);

    let draft = &app.view().drafts[0];
    assert_eq!(draft.anchor().unwrap().side, Side::Right);
    assert_eq!(draft.body, "this allocates on every call");
    assert!(draft.anchor().unwrap().is_multiline());
    assert!(
        draft.anchor().unwrap().start_line < draft.anchor().unwrap().end_line
    );
    assert_eq!(
        *draft.rows().unwrap(),
        added..=added + 2,
        "the whole block is covered"
    );
}

/// A selection running from deletions into additions used to collapse onto the
/// one line that had a new-file number; it spans both sides now.
#[test]
fn a_selection_across_both_sides_keeps_the_whole_block() {
    let mut app = load();

    open_patch(
        &mut app,
        "@@ -1,4 +1,4 @@\n context\n-gone one\n-gone two\n+added one\n context after",
    );
    move_to(&mut app, 1);

    // context, -gone one, -gone two, +added one
    press(&mut app, "V3j");
    press(&mut app, "c");
    replace_prompt(&mut app, "rewrite this");
    act(&mut app, &Action::CommitComment);

    let anchor = *app.view().drafts[0].anchor().unwrap();
    assert_eq!(anchor.start_side, Side::Left, "starts on the deletions");
    assert_eq!(anchor.start_line, 2, "the first deleted line");
    assert_eq!(anchor.side, Side::Right, "ends on the addition");
    assert_eq!(anchor.end_line, 2, "the added line");
    assert!(anchor.is_multiline(), "a cross-side span is never one line");
}

/// Ending back on a deletion has no cross-side form, so it stays on the left
/// rather than pairing a right-hand start with a left-hand end.
#[test]
fn a_selection_ending_in_deletions_stays_on_the_old_side() {
    let mut app = load();

    open_patch(
        &mut app,
        "@@ -1,3 +1,3 @@\n context\n-gone one\n-gone two\n",
    );
    move_to(&mut app, 1);

    press(&mut app, "V2j");
    press(&mut app, "c");
    replace_prompt(&mut app, "drop these");
    act(&mut app, &Action::CommitComment);

    let anchor = *app.view().drafts[0].anchor().unwrap();
    assert_eq!(anchor.start_side, Side::Left);
    assert_eq!(anchor.side, Side::Left);
    assert_eq!((anchor.start_line, anchor.end_line), (2, 3));
}

#[test]
fn an_empty_comment_is_discarded() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    assert_eq!(app.view().mode, Mode::Insert);

    act(&mut app, &Action::CommitComment);
    assert!(app.view().drafts.is_empty());
    assert_eq!(app.view().mode, Mode::Normal);
}

/// Work is not thrown away on one key: the first escape arms and says so, and
/// the second is what discards.
#[test]
fn cancelling_keeps_the_buffer_out_of_the_drafts() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");

    replace_prompt(&mut app, "never mind");

    let mut input = InputRouter::default();
    let cancel = KeyEvent::new(KeyCode::Escape, Modifiers::NONE);
    assert_eq!(
        send(&mut input, &mut app, cancel),
        DispatchResult::Applied(Action::CancelComment)
    );
    assert!(app.view().composer.is_some(), "the first escape only warns");
    assert_eq!(app.view().status, "esc again to discard");
    assert_eq!(app.view().mode, Mode::Insert);

    send(&mut input, &mut app, cancel);
    assert!(app.view().composer.is_none());
    assert!(app.view().drafts.is_empty());
    assert_eq!(app.view().mode, Mode::Normal);
}

/// Anything but a second escape stands the composer back down, so a stray key
/// cannot leave it one press from losing the body.
#[test]
fn typing_after_an_escape_disarms_the_discard() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "keep me");

    let mut input = InputRouter::default();
    let cancel = KeyEvent::new(KeyCode::Escape, Modifiers::NONE);
    send(&mut input, &mut app, cancel);
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('x'), Modifiers::NONE),
    );
    assert!(!app.view().composer.unwrap().is_discard_armed);

    send(&mut input, &mut app, cancel);
    assert!(app.view().composer.is_some(), "the count started over");
}

/// A reopened draft that was not touched closes on one key: there is nothing to
/// lose.
#[test]
fn escaping_an_unchanged_composer_closes_it_at_once() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "saved");
    act(&mut app, &Action::CommitComment);

    press(&mut app, "e");
    let mut input = InputRouter::default();
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Escape, Modifiers::NONE),
    );

    assert!(app.view().composer.is_none());
    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!(app.view().drafts.len(), 1, "the draft is untouched");
}

#[test]
fn insert_mode_reserves_app_chords_and_forwards_editor_keys() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");

    let mut input = InputRouter::default();

    // A bare letter belongs to the editor widget, not the app keymap.
    let letter = KeyEvent::new(KeyCode::Char('s'), Modifiers::NONE);
    assert_eq!(
        send(&mut input, &mut app, letter),
        DispatchResult::ForwardedToEditor
    );
    assert_eq!(app.view().composer.unwrap().editor.text(), "s");

    // Extra modifiers do not accidentally trigger an application chord.
    let modified =
        KeyEvent::new(KeyCode::Char('s'), Modifiers::CONTROL | Modifiers::ALT);
    assert_eq!(
        send(&mut input, &mut app, modified),
        DispatchResult::ForwardedToEditor
    );
    assert!(app.view().composer.is_some());

    // Shifted Enter is the newline; the bare one saves.
    let newline = KeyEvent::new(KeyCode::Enter, Modifiers::SHIFT);
    assert_eq!(
        send(&mut input, &mut app, newline),
        DispatchResult::ForwardedToEditor
    );
    assert_eq!(app.view().composer.unwrap().editor.text(), "s\n");

    assert_eq!(
        send(&mut input, &mut app, KeyEvent::from(KeyCode::Enter)),
        DispatchResult::Applied(Action::CommitComment)
    );
    assert!(app.view().composer.is_none());
    assert_eq!(
        app.view().drafts[0].body,
        "s",
        "the trailing newline is trimmed"
    );
}

const fn ctrl(character: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(character), Modifiers::CONTROL)
}

fn type_line(input: &mut InputRouter, app: &mut App, text: &str) {
    for character in text.chars() {
        send(
            input,
            app,
            KeyEvent::new(KeyCode::Char(character), Modifiers::NONE),
        );
    }
}

/// The composer is the one prompt whose keys otherwise belong to the editor
/// widget, and it takes the same chords.
#[test]
fn the_composer_answers_to_them_too() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");

    let mut input = InputRouter::default();
    type_line(&mut input, &mut app, "one two");
    send(&mut input, &mut app, ctrl('a'));
    type_line(&mut input, &mut app, "> ");

    assert_eq!(app.view().composer.unwrap().editor.text(), "> one two");
}

/// Moving around inside a recalled line is not typing over it, so the next
/// recall goes on back through the history rather than starting again.
#[test]
fn a_motion_keeps_the_place_in_the_history() {
    let mut app = load();
    ex(&mut app, "12");
    ex(&mut app, "nope");

    let mut input = InputRouter::default();
    send(&mut input, &mut app, KeyEvent::from(KeyCode::Char(':')));

    send(&mut input, &mut app, ctrl('p'));
    assert_eq!(app.view().command_line.unwrap().text(), "nope");

    send(&mut input, &mut app, ctrl('a'));
    send(&mut input, &mut app, ctrl('p'));
    assert_eq!(app.view().command_line.unwrap().text(), "12");
}

#[test]
fn paste_is_routed_only_to_an_open_composer() {
    let mut app = load();
    let mut input = InputRouter::default();

    assert_eq!(
        paste(&mut input, &mut app, "ignored"),
        DispatchResult::Ignored
    );

    park_on_code(&mut app);
    press(&mut app, "c");
    assert_eq!(
        paste(&mut input, &mut app, "pasted text"),
        DispatchResult::ForwardedToEditor
    );
    assert_eq!(app.view().composer.unwrap().editor.text(), "pasted text");
}

/// GitHub anchors a span inside one hunk and rejects the whole review over one
/// that is not, so the selection has to be refused before anything is typed.
#[test]
fn a_selection_across_a_hunk_header_is_not_commentable() {
    let mut app = load();
    open_patch(
        &mut app,
        "@@ -1,2 +1,2 @@\n context\n+first hunk\n@@ -20,2 +20,2 @@\n more context\n+second hunk",
    );
    move_to(&mut app, 1);

    // context, +first hunk, @@ header, more context
    press(&mut app, "V3j");
    press(&mut app, "c");

    assert!(app.view().composer.is_none());
    assert!(
        app.view().status.contains("cannot comment"),
        "{}",
        app.view().status
    );
    // The selection survives the refusal, so it can be shrunk and retried.
    assert_eq!(app.view().mode, Mode::Visual);

    let mut input = InputRouter::default();
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Escape, Modifiers::NONE),
    );
    move_to(&mut app, 1);
    press(&mut app, "V1j");
    press(&mut app, "c");

    assert_eq!(
        app.view().mode,
        Mode::Insert,
        "one hunk still takes a comment"
    );
}

#[test]
fn ctrl_c_quits_from_every_mode() {
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), Modifiers::CONTROL);

    for mode in [
        Mode::Normal,
        Mode::Visual,
        Mode::Insert,
        Mode::Filter,
        Mode::Search,
        Mode::CommandLine,
        Mode::Help,
        Mode::Commits,
        Mode::Themes,
        Mode::Submit,
    ] {
        let mut app = load();
        match mode {
            Mode::Normal => {}
            Mode::Visual => press(&mut app, "V"),
            Mode::Insert => {
                park_on_code(&mut app);
                press(&mut app, "c");
            }
            Mode::Filter => {
                focus_pane(&mut app, Pane::Files);
                press(&mut app, "/");
            }
            Mode::Search => press(&mut app, "/"),
            Mode::CommandLine => press(&mut app, ":"),
            Mode::Help => press(&mut app, "?"),
            Mode::Overview => unreachable!("the review has no overview panel"),
            Mode::Commits => press(&mut app, "L"),
            Mode::Themes => act(&mut app, &Action::OpenThemes),
            Mode::Submit => press(&mut app, "s"),
        }
        assert_eq!(app.view().mode, mode);

        let mut input = InputRouter::default();
        assert_eq!(
            send(&mut input, &mut app, ctrl_c),
            DispatchResult::Applied(Action::Quit)
        );
        assert!(app.should_quit(), "Ctrl+C should quit from {mode:?}");
    }
}

/// `<Esc>` used to quit outright, which is the one thing nobody means by it:
/// it is the key you press to get out of a state you did not want to be in.
#[test]
fn escape_says_how_to_quit_rather_than_quitting() {
    let mut app = load();
    let mut input = InputRouter::default();
    assert_eq!(
        send(&mut input, &mut app, KeyCode::Escape.into()),
        DispatchResult::Applied(Action::Escape)
    );
    assert!(!app.should_quit());
    assert_eq!(app.view().status, "press q to quit");

    press(&mut app, "q");
    assert!(app.should_quit());
}

/// Moving through the theme list recolors the app. Enter keeps the theme
/// under the cursor and Esc goes back to the one in use when it opened.
#[test]
fn the_theme_list_previews_and_keeps_or_restores() {
    let mut app = load();
    let original = app.theme();

    act(&mut app, &Action::OpenThemes);
    assert_eq!(app.view().mode, Mode::Themes);
    press(&mut app, "j");
    assert_ne!(app.theme(), original, "moving previews the next theme");

    act(&mut app, &Action::CloseOverlay);
    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!(app.theme(), original, "esc restores the theme");

    act(&mut app, &Action::OpenThemes);
    press(&mut app, "j");
    let previewed = app.theme();
    act(&mut app, &Action::PickTheme);
    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!(app.theme(), previewed, "enter keeps it");
    assert!(!app.should_quit() && !app.is_picked());
}

/// A light and dark pair is not in the list, so opening it must not swap the
/// pair for whatever row the cursor lands on. Finding a theme by name previews
/// it as it is typed.
#[test]
fn the_theme_list_opens_without_switching_and_finds_by_name() {
    let mut app = load();
    let pair = Schemes::parse("light:github,dark:nord").unwrap();
    app.set_theme(Theme::new(pair, None));
    let original = app.theme();

    act(&mut app, &Action::OpenThemes);
    assert_eq!(app.theme(), original);

    press(&mut app, "/zenburn");
    let zenburn = Schemes::parse("zenburn").unwrap();
    assert_eq!(app.theme().schemes, zenburn, "typing a find previews");
}

/// Naming the theme skips the list: it switches at once and stays.
#[test]
fn a_theme_named_on_the_command_line_switches_to_it() {
    let mut app = load();
    let mut input = InputRouter::default();

    press(&mut app, ":colo zenburn");
    send(&mut input, &mut app, KeyCode::Enter.into());

    let zenburn = Schemes::parse("zenburn").unwrap();
    assert_eq!(app.theme().schemes, zenburn);
    assert_eq!(app.view().mode, Mode::Normal);
}

#[test]
fn filtering_narrows_the_tree_and_survives_commit() {
    let mut app = load();
    focus_pane(&mut app, Pane::Files);
    let mut input = InputRouter::default();

    press(&mut app, "/auth_check");
    assert_eq!(app.view().mode, Mode::Filter);
    assert_eq!(app.filtered_file_indices(), vec![2, 3]);

    send(&mut input, &mut app, KeyEvent::from(KeyCode::Up));
    assert_eq!(app.view().selected_file, 2, "up steps back through matches");

    send(&mut input, &mut app, KeyCode::Enter.into());
    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!(app.filter_query().as_deref(), Some("auth_check"));

    // Both matches share one directory, which names the pane rather than taking
    // a row, so the filtered tree is a flat list of the two.
    for (keys, selected) in [("j", 3), ("gg", 2), ("G", 3)] {
        press(&mut app, keys);
        assert_eq!(
            app.view().selected_file,
            selected,
            "{keys} stays within the matches"
        );
        assert_eq!(app.tree_directory(), None, "{keys} lands on a file");
    }

    send(&mut input, &mut app, KeyCode::Enter.into());
    assert_eq!(
        app.view().pane,
        Pane::Diff,
        "enter opens the selected match"
    );
}

#[test]
fn escape_puts_the_cursor_back_where_the_filter_found_it() {
    let mut app = load();
    focus_pane(&mut app, Pane::Files);
    let original_file = app.view().selected_file;
    let mut input = InputRouter::default();

    press(&mut app, "/");
    paste(&mut input, &mut app, "nothing\nwill\rmatch");
    assert!(app.filtered_file_indices().is_empty());

    send(&mut input, &mut app, KeyCode::Enter.into());
    assert_eq!(
        app.view().mode,
        Mode::Filter,
        "enter will not commit an empty result"
    );

    send(&mut input, &mut app, KeyCode::Escape.into());
    assert!(app.view().file_filter.is_none());
    assert_eq!(app.view().selected_file, original_file);

    // `/` opens on the whole tree rather than onto the committed query, so a
    // second one types a new filter instead of extending the old one.
    press(&mut app, "/auth_check");
    send(&mut input, &mut app, KeyCode::Enter.into());
    select_file(&mut app, 2);

    press(&mut app, "/");
    assert_eq!(app.filter_query().as_deref(), Some(""), "`/` opens clean");
    assert_eq!(
        app.filtered_file_indices().len(),
        app.view().files.len(),
        "and on every file"
    );

    press(&mut app, "_test");
    assert_eq!(app.filter_query().as_deref(), Some("_test"));

    send(&mut input, &mut app, KeyCode::Escape.into());
    assert!(app.view().file_filter.is_none(), "and leaves none behind");
    assert_eq!(app.view().selected_file, 2, "but the cursor goes back");
}

#[test]
fn comment_jump_crosses_files_and_skips_resolved_threads() {
    let mut app = load();
    select_file(&mut app, 0);
    move_to(&mut app, 0);
    focus_pane(&mut app, Pane::Files);

    let unresolved = fixture_threads()
        .into_iter()
        .find(|thread| !thread.is_resolved)
        .unwrap();

    press(&mut app, "}");

    assert_eq!(app.view().pane, Pane::Diff);
    assert_eq!(
        app.view().files[app.view().selected_file].path,
        unresolved.path
    );
    assert_eq!(focused_thread(&app), Some(&*unresolved.id));
    assert!(unresolved.anchors_to(
        &app.view().files[app.view().selected_file].lines[app.view().cursor]
    ));
}

/// The conversations are a ring. Walking off the last one comes back to the
/// first, so a review read from the middle never hides what is above it. Each
/// landing says how far round the ring it is.
#[test]
fn comment_jump_wraps_round_to_the_first() {
    let mut app = load();
    let order: Vec<usize> = layout_of(&app).files.files().collect();
    let (top, bottom) = (order[0], order[order.len() - 1]);
    let mut threads = threads_in_file(&app, top, 1);
    threads.extend(threads_in_file(&app, bottom, 1));
    replace_threads(&mut app, threads);

    select_file(&mut app, top);
    move_to(&mut app, 0);
    press(&mut app, "}");
    let first = (app.view().selected_file, app.view().focused_card.cloned());
    assert_eq!(first.0, top);
    assert_eq!(focused_thread(&app), Some(&*format!("thread-{top}-0")));
    assert_eq!(app.view().status, "comment 1/2");

    press(&mut app, "}");
    assert_eq!(app.view().selected_file, bottom);
    assert_eq!(app.view().status, "comment 2/2");

    press(&mut app, "}");
    assert_eq!(
        (app.view().selected_file, app.view().focused_card.cloned()),
        first
    );
    assert_eq!(app.view().status, "comment 1/2 · wrapped to the top");

    press(&mut app, "{");
    assert_eq!(app.view().status, "comment 2/2 · wrapped to the bottom");
}

/// `}` passes over a settled thread. `:cn!` stops on it, and counts it.
#[test]
fn comment_jump_reaches_settled_threads_when_asked() {
    let mut app = load();
    let top = layout_of(&app).files.files().next().unwrap();
    let mut threads = threads_in_file(&app, top, 2);
    threads[0].is_resolved = true;
    replace_threads(&mut app, threads);

    select_file(&mut app, top);
    move_to(&mut app, 0);
    press(&mut app, "}");
    assert_eq!(focused_thread(&app), Some(&*format!("thread-{top}-1")));
    assert_eq!(app.view().status, "comment 1/1");

    move_to(&mut app, 0);
    act(&mut app, &Action::NextComment(1, Threads::All));
    assert_eq!(focused_thread(&app), Some(&*format!("thread-{top}-0")));
    assert_eq!(app.view().status, "comment 1/2");
}

/// With nothing anywhere to jump to, the key still has to say why the reader
/// did not move.
#[test]
fn comment_jump_reports_when_there_are_none() {
    let mut app = App::new();
    app.start();
    app.set_files(parse_files(include_bytes!("fixtures/files.json")).unwrap());
    focus_pane(&mut app, Pane::Diff);

    press(&mut app, "}");
    assert_eq!(app.view().status, "comments are still loading");

    let mut meta = parse_meta(include_bytes!("fixtures/meta.json")).unwrap();
    meta.threads.clear();
    app.receive(AppMessage::Meta {
        generation: 1,
        outcome: Ok(Box::new(meta)),
    });
    press(&mut app, "}");
    assert_eq!(app.view().status, "no more comments");
}

fn thread_count(app: &App) -> usize {
    app.view().threads_by_path.values().map(Vec::len).sum()
}

#[test]
fn threads_show_as_they_arrive_on_the_first_load_only() {
    let mut app = App::new();
    app.start();
    app.set_files(parse_files(include_bytes!("fixtures/files.json")).unwrap());
    let meta = parse_meta(include_bytes!("fixtures/meta.json")).unwrap();
    let mut partial = meta.clone();
    partial.threads.truncate(1);

    app.receive(AppMessage::PartialMeta {
        generation: 1,
        meta: Box::new(partial.clone()),
    });
    assert_eq!(thread_count(&app), 1);

    let total = meta.threads.len();
    app.receive(AppMessage::Meta {
        generation: 1,
        outcome: Ok(Box::new(meta)),
    });
    assert_eq!(thread_count(&app), total);

    act(&mut app, &Action::Refresh);
    assert!(
        app.take_effects()
            .contains(&Effect::FetchMeta { generation: 2 })
    );
    app.receive(AppMessage::PartialMeta {
        generation: 2,
        meta: Box::new(partial),
    });
    assert_eq!(thread_count(&app), total);
}

#[test]
fn comment_jump_points_at_resolved_threads_when_no_open_ones_are_left() {
    let mut app = App::new();
    app.start();
    app.set_files(parse_files(include_bytes!("fixtures/files.json")).unwrap());
    let mut meta = parse_meta(include_bytes!("fixtures/meta.json")).unwrap();
    for thread in &mut meta.threads {
        thread.is_resolved = true;
    }
    app.receive(AppMessage::Meta {
        generation: 1,
        outcome: Ok(Box::new(meta)),
    });
    focus_pane(&mut app, Pane::Diff);

    press(&mut app, "}");

    assert_eq!(
        app.view().status,
        "no more open comments, :cn! visits resolved ones"
    );
}

/// `]` and `[` treat the tree as a ring for the same reason `}` does.
#[test]
fn stepping_past_either_end_of_the_tree_comes_round() {
    let mut app = load();
    let last = layout_of(&app).files.files().count() - 1;
    let order: Vec<usize> = layout_of(&app).files.files().collect();

    select_file(&mut app, order[last]);
    press(&mut app, "]");
    assert_eq!(app.view().selected_file, order[0]);
    assert_eq!(app.view().status, "wrapped to the top");

    press(&mut app, "[");
    assert_eq!(app.view().selected_file, order[last]);
    assert_eq!(app.view().status, "wrapped to the bottom");

    // A count that laps the tree lands where a bare step would.
    select_file(&mut app, order[0]);
    press(&mut app, &format!("{}]", order.len() + 1));
    assert_eq!(app.view().selected_file, order[1]);
}

#[test]
fn comment_jump_steps_through_every_thread_in_a_file() {
    let mut app = load();
    let file = app.view().files[app.view().selected_file].clone();

    let rows: Vec<usize> = file
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.new_line.is_some())
        .map(|(row, _)| row)
        .take(3)
        .collect();

    let template = fixture_threads().remove(0);
    let threads: Vec<prtui_core::ReviewThread> = rows
        .iter()
        .enumerate()
        .map(|(index, &row)| prtui_core::ReviewThread {
            id: format!("thread-{index}").into(),
            path: file.path.clone(),
            line: file.lines[row].new_line,
            original_line: None,
            is_resolved: false,
            is_outdated: false,
            ..template.clone()
        })
        .collect();
    set_threads_for_path(&mut app, &file.path, threads);

    move_to(&mut app, 0);

    for &row in &rows {
        press(&mut app, "}");
        assert_eq!(app.view().cursor, row);
    }
    assert_eq!(focused_thread(&app), Some("thread-2"));

    for &row in rows.iter().rev().skip(1) {
        press(&mut app, "{");
        assert_eq!(app.view().cursor, row);
    }
    assert_eq!(focused_thread(&app), Some("thread-0"));
}

fn search_for(app: &mut App, query: &str) -> InputRouter {
    let mut input = InputRouter::default();

    focus_pane(app, Pane::Diff);
    send(
        &mut input,
        app,
        KeyEvent::new(KeyCode::Char('/'), Modifiers::NONE),
    );
    paste(&mut input, app, query);

    input
}

#[test]
fn n_cycles_every_match_and_wraps_at_the_end() {
    let mut app = load();
    let mut input = search_for(&mut app, "cobra");
    send(&mut input, &mut app, KeyCode::Enter.into());

    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!(summary(&app).0, 1, "accepting lands on the first match");

    let total = found(&app).len();
    assert!(total > 1, "a one-match needle cannot exercise wrapping");

    let mut visited = vec![app.view().cursor];
    for _ in 1..total {
        press(&mut app, "n");
        visited.push(app.view().cursor);
    }
    assert_eq!(summary(&app).0, total, "n reaches the last match");

    let mut distinct = visited.clone();
    distinct.dedup();
    assert_eq!(distinct, visited, "each press advances to a new row");

    press(&mut app, "n");
    assert_eq!(
        app.view().cursor,
        visited[0],
        "the last match wraps to the first"
    );
    assert_eq!(summary(&app).0, 1);

    press(&mut app, "N");
    assert_eq!(
        app.view().cursor,
        *visited.last().unwrap(),
        "N off the front wraps to the last match"
    );

    for expected in visited.iter().rev().skip(1) {
        press(&mut app, "N");
        assert_eq!(
            app.view().cursor,
            *expected,
            "N retraces the list in reverse"
        );
    }
    assert_eq!(summary(&app).0, 1);
}

#[test]
fn search_matches_comment_bodies_and_focuses_the_thread() {
    let mut app = load();
    let thread = park_on_unresolved_thread(&mut app);
    move_to(&mut app, 0);

    let word = thread.comments[0]
        .body
        .split_whitespace()
        .find(|word| word.len() > 5 && word.chars().all(char::is_alphanumeric))
        .expect("fixture comment has a searchable word")
        .to_string();

    let mut input = search_for(&mut app, &word);
    send(&mut input, &mut app, KeyCode::Enter.into());

    let matches = found(&app);
    assert!(
        matches
            .iter()
            .any(|hit| hit.card() == Some(Card::Thread(thread.id.clone()))),
        "the comment body should match"
    );

    for _ in 0..matches.len() {
        if focused_thread(&app) == Some(&*thread.id) {
            break;
        }
        press(&mut app, "n");
    }

    assert_eq!(focused_thread(&app), Some(&*thread.id));
    assert!(thread.anchors_to(
        &app.view().files[app.view().selected_file].lines[app.view().cursor]
    ));
}

#[test]
fn escape_restores_the_diff_position_the_search_previewed_away_from() {
    let mut app = load();
    move_to(&mut app, 30);
    let origin = (app.view().cursor, app.view().diff_scroll);
    let needle = app.view().files[app.view().selected_file].lines[9]
        .text
        .trim()
        .to_string();

    let mut input = search_for(&mut app, &needle);
    assert_ne!(app.view().cursor, origin.0, "typing previews a match");

    send(&mut input, &mut app, KeyCode::Escape.into());

    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!((app.view().cursor, app.view().diff_scroll), origin);
    assert!(app.view().search.is_none());
}

/// The two boxes used to disagree: the diff was smartcase and the tree was
/// unconditionally case-insensitive. One matcher now serves both.
#[test]
fn the_tree_filter_reads_case_the_way_the_diff_search_does() {
    let mut app = load();
    focus_pane(&mut app, Pane::Files);

    press(&mut app, "/verify");
    assert_eq!(
        app.filtered_file_indices().len(),
        2,
        "lowercase ignores case"
    );

    act(&mut app, &Action::CancelFileFilter);
    press(&mut app, "/Verify");
    assert!(
        app.filtered_file_indices().is_empty(),
        "a capital makes the query exact, and no path spells it that way"
    );
}

#[test]
fn escape_clears_a_committed_search_before_anything_else() {
    let mut app = load();
    let mut input = search_for(&mut app, "cobra");
    send(&mut input, &mut app, KeyCode::Enter.into());
    assert!(app.view().search.is_some());

    send(&mut input, &mut app, KeyCode::Escape.into());
    assert!(app.view().search.is_none());
    assert!(
        !app.should_quit(),
        "the first escape only clears the pattern"
    );

    send(&mut input, &mut app, KeyCode::Escape.into());
    assert!(!app.should_quit());
    assert_eq!(app.view().status, "press q to quit");
}

#[test]
fn ctrl_d_and_ctrl_u_step_by_half_a_viewport() {
    let mut app = load();
    focus_pane(&mut app, Pane::Diff);
    let mut input = InputRouter::default();
    let half = layout_of(&app).diff_viewport() / 2;

    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('d'), Modifiers::CONTROL),
    );
    assert!(
        (1..=half).contains(&app.view().cursor),
        "ctrl-d advances at most half a viewport, landed on {}",
        app.view().cursor
    );

    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('u'), Modifiers::CONTROL),
    );
    assert_eq!(app.view().cursor, 0, "ctrl-u walks the same distance back");
}

#[test]
fn match_motions_find_the_nearest_hit_from_an_unmatched_row() {
    let mut app = load();
    let mut input = search_for(&mut app, "cobra");
    send(&mut input, &mut app, KeyCode::Enter.into());

    let rows: Vec<usize> = found(&app).iter().map(Match::row).collect();
    let gap = (rows[0] + 1..rows[1])
        .next()
        .expect("fixture needs a gap between the first two hits");

    move_to(&mut app, gap);
    press(&mut app, "n");
    assert_eq!(
        app.view().cursor,
        rows[1],
        "n takes the first hit at or after the cursor"
    );

    move_to(&mut app, gap);
    press(&mut app, "N");
    assert_eq!(
        app.view().cursor,
        rows[0],
        "N takes the last hit at or before the cursor"
    );

    move_to(&mut app, rows[rows.len() - 1] + 1);
    press(&mut app, "n");
    assert_eq!(
        app.view().cursor,
        rows[0],
        "n past the final hit wraps to the first"
    );

    move_to(&mut app, rows[0].saturating_sub(1));
    press(&mut app, "N");
    assert_eq!(
        app.view().cursor,
        rows[rows.len() - 1],
        "N before the first hit wraps to the last"
    );
}

#[test]
fn brace_motions_find_the_nearest_comment_from_an_unanchored_row() {
    let mut app = load();
    let index = app.view().selected_file;
    let path = app.view().files[index].path.clone();
    let threads: Vec<_> = threads_in_file(&app, index, 7)
        .into_iter()
        .step_by(3)
        .collect();
    set_threads_for_path(&mut app, &path, threads.clone());

    let rows: Vec<_> = threads
        .iter()
        .map(|thread| {
            app.view().files[index]
                .lines
                .iter()
                .position(|line| thread.anchors_to(line))
                .unwrap()
        })
        .collect();

    // The middle stop is neither the first nor the last, so landing on it
    // rules out a jump to either end.
    move_to(&mut app, rows[0] + 1);
    press(&mut app, "}");
    assert_eq!(app.view().cursor, rows[1], "}} reaches the comment below");
    assert_eq!(focused_thread(&app), Some(&*threads[1].id));

    move_to(&mut app, rows[2] - 1);
    press(&mut app, "{");
    assert_eq!(app.view().cursor, rows[1], "{{ reaches the comment above");
    assert_eq!(focused_thread(&app), Some(&*threads[1].id));
}

/// Every prompt opens clean, so recall is the only way back to an earlier one.
/// All three walk the same history path, so one test holds them to it.
#[test]
fn every_prompt_recalls_what_was_typed_into_it() {
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), Modifiers::CONTROL);

    // (opening key, two entries to run, the pane the prompt belongs to)
    let prompts: [(char, [&str; 2], Pane); 3] = [
        ('/', ["cobra", "bundle"], Pane::Diff),
        ('/', ["auth", "verify"], Pane::Files),
        (':', ["noh", "7"], Pane::Diff),
    ];

    for (open, entries, pane) in prompts {
        let mut app = load();
        focus_pane(&mut app, pane);
        let mut input = InputRouter::default();

        for entry in entries {
            send(
                &mut input,
                &mut app,
                KeyEvent::new(KeyCode::Char(open), Modifiers::NONE),
            );
            paste(&mut input, &mut app, entry);
            send(&mut input, &mut app, KeyCode::Enter.into());
        }

        send(
            &mut input,
            &mut app,
            KeyEvent::new(KeyCode::Char(open), Modifiers::NONE),
        );
        assert_eq!(
            prompt_text(&app),
            Some(String::new()),
            "{open} in {pane:?} opens clean"
        );

        send(&mut input, &mut app, ctrl('p'));
        assert_eq!(prompt_text(&app).as_deref(), Some(entries[1]));
        send(&mut input, &mut app, ctrl('p'));
        assert_eq!(prompt_text(&app).as_deref(), Some(entries[0]));
        send(&mut input, &mut app, ctrl('n'));
        assert_eq!(prompt_text(&app).as_deref(), Some(entries[1]));

        // Typing moves off the recall, so the next one starts from the end.
        paste(&mut input, &mut app, "x");
        send(&mut input, &mut app, ctrl('p'));
        assert_eq!(prompt_text(&app).as_deref(), Some(entries[1]));
    }
}

/// Whichever line is open, read as text.
fn prompt_text(app: &App) -> Option<String> {
    match app.view().mode {
        Mode::Filter => app.filter_query(),
        Mode::Search => app.search_query().map(str::to_owned),
        Mode::CommandLine => app.view().command_line.map(CommentEditor::text),
        _ => None,
    }
}

/// Cancelling used to put the previous pattern back, which made `/` feel like
/// it had not cleared anything.
#[test]
fn cancelling_a_search_leaves_no_pattern_behind() {
    let mut app = load();
    let mut input = search_for(&mut app, "cobra");
    send(&mut input, &mut app, KeyCode::Enter.into());
    assert!(app.view().search.is_some());

    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('/'), Modifiers::NONE),
    );
    send(&mut input, &mut app, KeyCode::Escape.into());

    assert!(
        app.view().search.is_none(),
        "the old pattern does not come back"
    );
    assert_eq!(app.view().mode, Mode::Normal);
}

/// Each draft is filed against the pending review as it is written, so the
/// first one opens that review and the rest join it.
#[test]
fn every_draft_is_filed_against_one_pending_review() {
    let mut app = load();
    let added: Vec<usize> = app.view().files[app.view().selected_file]
        .lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.kind == prtui_core::LineKind::Added)
        .map(|(row, _)| row)
        .collect();

    move_to(&mut app, added[0]);
    press(&mut app, "c");
    replace_prompt(&mut app, "first");
    act(&mut app, &Action::CommitComment);

    let opening = take_requests(&mut app);
    let Request::AddThread { draft, thread } = &opening[0] else {
        panic!("expected a draft request, got {:?}", opening[0]);
    };

    assert_eq!(thread.parent, Parent::PullRequest("PR_fixture".into()));
    assert_eq!(thread.body, "first");
    let anchor = thread.anchor.expect("line comment has an anchor");
    assert_eq!(anchor.side, Side::Right);
    assert!(
        !anchor.is_multiline(),
        "a single-line comment sends no span"
    );

    app.finish(Ok(Sent::ThreadAdded {
        draft: *draft,
        review: "PRR_1".into(),
        comment: "PRRC_1".into(),
    }));
    assert_eq!(app.view().drafts[0].sync, Sync::Synced);

    // Well clear of the first draft, so this is a second one and not a revision.
    move_to(
        &mut app,
        *added.iter().find(|row| **row > added[0] + 4).unwrap(),
    );
    press(&mut app, "V2jc");
    replace_prompt(&mut app, "spanning");
    act(&mut app, &Action::CommitComment);

    let joining = take_requests(&mut app);
    let Request::AddThread { thread, .. } = &joining[0] else {
        panic!("expected a draft request, got {:?}", joining[0]);
    };

    assert_eq!(
        thread.parent,
        Parent::Review("PRR_1".into()),
        "joins the review"
    );
    let anchor = thread.anchor.expect("line comment has an anchor");
    assert!(anchor.start_line < anchor.end_line);
    assert_eq!(anchor.start_side, Side::Right);
}

/// Everything the review carries is already on GitHub, so submitting sends a
/// verdict against the pending review and nothing else.
#[test]
fn submitting_publishes_the_pending_review() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "first");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    press(&mut app, "s");
    assert_eq!(app.view().mode, Mode::Submit);
    replace_prompt(&mut app, "looks good");
    act(&mut app, &Action::CycleEvent(1));
    act(&mut app, &Action::CommitSubmit);

    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!(app.view().in_flight, 1);
    assert_eq!(
        take_requests(&mut app),
        vec![Request::Review {
            parent: Parent::Review("PRR_1".into()),
            event: ReviewEvent::Approve,
            body: "looks good".into(),
        }]
    );

    // The drafts only retire once GitHub has actually taken them.
    assert_eq!(app.view().drafts.len(), 1);
    app.finish(Ok(Sent::Review));
    assert!(app.view().drafts.is_empty());
    assert_eq!(app.view().in_flight, 0);
}

/// A draft still in flight would not be part of the review it is meant for, so
/// the verdict waits for it rather than publishing without it.
#[test]
fn submitting_waits_for_a_draft_still_saving() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "hold on");
    act(&mut app, &Action::CommitComment);
    take_requests(&mut app);

    press(&mut app, "s");
    replace_prompt(&mut app, "summary");
    act(&mut app, &Action::CommitSubmit);

    assert_eq!(app.view().status, "a draft is still saving");
    assert!(take_requests(&mut app).is_empty());
    assert_eq!(app.view().mode, Mode::Submit);
}

#[test]
fn a_failed_submission_keeps_the_drafts() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "keep me");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    press(&mut app, "s");
    replace_prompt(&mut app, "a summary");
    act(&mut app, &Action::CommitSubmit);
    assert_eq!(take_requests(&mut app).len(), 1);

    app.finish(Err(Failure::Review(
        "HTTP 422: line must be part of the diff".into(),
    )));
    assert_eq!(app.view().drafts.len(), 1);
    assert!(
        app.view().status.starts_with("error:"),
        "{}",
        app.view().status
    );

    // The summary comes back with GitHub's reason attached, since the status
    // bar shows one line of it and the reason is what has to be acted on.
    let submission = app.view().submission.expect("the overlay is back");
    assert_eq!(app.view().mode, Mode::Submit);
    assert_eq!(submission.editor.text(), "a summary");
    assert_eq!(
        submission.error.as_deref(),
        Some("HTTP 422: line must be part of the diff")
    );
}

/// Reopening over an editor would take the keyboard away mid-word, so the
/// rejected review waits for the next `s` instead.
#[test]
fn a_rejection_mid_edit_holds_the_summary_until_asked_for() {
    let mut app = load();
    park_on_code(&mut app);

    press(&mut app, "s");
    choose(&mut app, ReviewEvent::RequestChanges);
    replace_prompt(&mut app, "fix this");
    act(&mut app, &Action::CommitSubmit);
    take_requests(&mut app);

    press(&mut app, "c");
    app.finish(Err(Failure::Review("HTTP 422: nope".into())));
    assert!(
        app.view().submission.is_none(),
        "the composer keeps the keyboard"
    );
    assert_eq!(app.view().mode, Mode::Insert);

    act(&mut app, &Action::CancelComment);
    press(&mut app, "s");
    let submission = app.view().submission.expect("the overlay is back");
    assert_eq!(submission.editor.text(), "fix this");
    assert_eq!(submission.event, ReviewEvent::RequestChanges);
    assert_eq!(submission.error.as_deref(), Some("HTTP 422: nope"));
}

/// The drafts only retire when GitHub answers, so a second review sent before
/// the first is answered would ship every one of them twice.
#[test]
fn a_second_review_waits_for_the_one_in_flight() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "once");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    press(&mut app, "s");
    replace_prompt(&mut app, "summary");
    act(&mut app, &Action::CommitSubmit);
    assert_eq!(take_requests(&mut app).len(), 1);

    press(&mut app, "s");
    replace_prompt(&mut app, "again");
    act(&mut app, &Action::CommitSubmit);

    assert_eq!(app.view().status, "a review is already going out");
    assert!(take_requests(&mut app).is_empty());
    assert_eq!(
        app.view().mode,
        Mode::Submit,
        "the overlay keeps what was typed"
    );
    assert_eq!(app.view().in_flight, 1);
}

/// A verdict with nothing under it has no pending review to publish, so it
/// files and submits one against the pull request itself.
#[test]
fn a_bare_approval_needs_neither_summary_nor_comments() {
    let mut app = load();
    press(&mut app, "s");

    // Approving is the one verdict GitHub takes without a summary, and it is a
    // verdict on its own, so nothing else has to accompany it.
    choose(&mut app, ReviewEvent::Approve);
    act(&mut app, &Action::CommitSubmit);

    assert!(app.view().drafts.is_empty());
    assert_eq!(app.view().in_flight, 1);
    assert_eq!(
        take_requests(&mut app),
        vec![Request::Review {
            parent: Parent::PullRequest("PR_fixture".into()),
            event: ReviewEvent::Approve,
            body: String::new(),
        }]
    );
}

/// GitHub answers a blank `COMMENT` or `REQUEST_CHANGES` with a bare 422, so
/// the overlay catches it first and keeps what was typed.
#[test]
fn a_verdict_that_needs_a_summary_says_so_before_sending() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "inline only");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    for (event, label) in [
        (ReviewEvent::Comment, "comment needs a summary"),
        (
            ReviewEvent::RequestChanges,
            "request changes needs a summary",
        ),
    ] {
        press(&mut app, "s");
        while app.view().submission.unwrap().event != event {
            act(&mut app, &Action::CycleEvent(1));
        }

        act(&mut app, &Action::CommitSubmit);
        assert_eq!(app.view().status, label);
        assert_eq!(
            app.view().mode,
            Mode::Submit,
            "the overlay stays open to type in"
        );
        assert!(take_requests(&mut app).is_empty());
        assert_eq!(app.view().drafts.len(), 1, "the draft is untouched");

        act(&mut app, &Action::CancelSubmit);
    }

    // Approving carries the same draft with no summary at all.
    press(&mut app, "s");
    act(&mut app, &Action::CycleEvent(1));
    act(&mut app, &Action::CommitSubmit);
    assert_eq!(app.view().mode, Mode::Normal);
    assert_eq!(app.view().in_flight, 1);
    assert!(matches!(
        take_requests(&mut app).as_slice(),
        [Request::Review {
            event: ReviewEvent::Approve,
            ..
        }]
    ));
}

#[test]
fn commenting_on_a_focused_thread_replies_to_it() {
    let mut app = load();
    let thread = park_on_unresolved_thread(&mut app);
    press(&mut app, "j");
    assert_eq!(focused_thread(&app), Some(&*thread.id));

    press(&mut app, "c");
    assert_eq!(app.view().mode, Mode::Insert);
    replace_prompt(&mut app, "good catch");
    act(&mut app, &Action::CommitComment);

    assert!(
        app.view().drafts.is_empty(),
        "a reply is not a review draft"
    );
    assert_eq!(
        take_requests(&mut app),
        vec![Request::Reply {
            in_reply_to: thread.reply_target().unwrap(),
            body: "good catch".into(),
        }]
    );
    assert_eq!(app.view().in_flight, 1);

    app.finish(Ok(Sent::Reply));
    assert_eq!(app.view().status, "reply posted");
}

/// Commenting under an open thread used to start a second thread beside it.
#[test]
fn commenting_on_a_thread_line_replies_without_focusing_the_card() {
    let mut app = load();
    let thread = park_on_unresolved_thread(&mut app);
    assert_eq!(focused_thread(&app), None);

    press(&mut app, "c");
    replace_prompt(&mut app, "good catch");
    act(&mut app, &Action::CommitComment);

    assert!(app.view().drafts.is_empty());
    assert_eq!(
        take_requests(&mut app),
        vec![Request::Reply {
            in_reply_to: thread.reply_target().unwrap(),
            body: "good catch".into(),
        }]
    );
}

#[test]
fn resolving_toggles_the_focused_thread() {
    let mut app = load();
    let thread = park_on_unresolved_thread(&mut app);
    press(&mut app, "j");

    press(&mut app, "R");
    assert_eq!(
        take_requests(&mut app),
        vec![Request::Resolve {
            thread_id: thread.id,
            is_resolved: true,
        }]
    );

    act(&mut app, &Action::LeaveThread);
    press(&mut app, "R");
    assert_eq!(app.view().status, "no thread selected");
    assert!(take_requests(&mut app).is_empty());
}

/// The mark is the server's, so a toggle sends the opposite of what the last
/// metadata fetch reported and waits for the refetch to say it landed.
///
/// Marking read also opens the next file, the way `]` would. Clearing the mark
/// does not: that is a reader coming back to the file, not leaving it.
#[test]
fn marking_a_file_viewed_toggles_it_and_steps_on() {
    let mut app = load();
    select_file(&mut app, 0);
    let path = app.view().files[0].path.clone();

    press(&mut app, "x");
    assert_eq!(
        take_requests(&mut app),
        vec![Request::SetViewed {
            pr: "PR_fixture".into(),
            path: path.clone(),
            is_viewed: true,
        }]
    );
    assert_eq!(app.view().selected_file, 1);

    // The mark is the app's once GitHub confirms it: no metadata fetch has to
    // land for the tick to show.
    app.finish(Ok(Sent::Viewed {
        path: path.clone(),
        is_viewed: true,
    }));
    assert_eq!(app.view().status, "file marked viewed");
    assert!(app.tree_row(0).unwrap().is_viewed);

    select_file(&mut app, 0);

    press(&mut app, "x");
    assert_eq!(
        take_requests(&mut app),
        vec![Request::SetViewed {
            pr: "PR_fixture".into(),
            path,
            is_viewed: false,
        }]
    );
    assert_eq!(app.view().selected_file, 0);
}

/// A file already marked is stepped over, not landed on: `x` there would clear
/// its mark, so walking the review with `x` would undo the last session.
#[test]
fn marking_a_file_viewed_steps_over_the_ones_already_read() {
    let mut app = load();
    app.set_meta(meta_marking_viewed(&app.view().files[1].path.clone()));
    select_file(&mut app, 0);

    press(&mut app, "x");

    assert_eq!(app.view().selected_file, 2);
}

/// The walk down the review is a lap: the file after the last one is the
/// first file still unread, not a dead end.
#[test]
fn marking_the_last_file_comes_round_to_the_first_unread() {
    let mut app = load();
    let last = app.view().files.len() - 1;
    select_file(&mut app, last);

    press(&mut app, "x");

    assert_eq!(take_requests(&mut app).len(), 1);
    assert_eq!(app.view().selected_file, 0);
}

/// Nothing left unread is not a failure, but the reader pressed a key and did
/// not move, so the bar says why.
#[test]
fn marking_the_only_unread_file_stays_on_it_and_says_so() {
    let mut app = load();
    let last = app.view().files.len() - 1;
    mark_viewed(&mut app, &(0..last).collect::<Vec<_>>());
    select_file(&mut app, last);

    press(&mut app, "x");

    assert_eq!(take_requests(&mut app).len(), 1);
    assert_eq!(app.view().selected_file, last);
    assert_eq!(app.view().status, "marking viewed… nothing left unviewed");
}

/// Takes the review's own marks over, the way a confirmation from GitHub
/// would, so a test can say which files have been read through.
fn mark_viewed(app: &mut App, files: &[usize]) {
    for &index in files {
        let path = app.view().files[index].path.clone();
        app.finish(Ok(Sent::Viewed {
            path,
            is_viewed: true,
        }));
    }
    take_requests(app);
}

/// The fixture as GitHub would send it back once `path` has been read through.
fn meta_marking_viewed(path: &str) -> prtui_core::Meta {
    let mut meta: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/meta.json")).unwrap();
    let files = meta["data"]["repository"]["pullRequest"]["files"]["nodes"]
        .as_array_mut()
        .unwrap();

    for file in files.iter_mut().filter(|file| file["path"] == path) {
        file["viewerViewedState"] = "VIEWED".into();
    }

    parse_meta(&serde_json::to_vec(&meta).unwrap()).unwrap()
}

#[test]
fn e_reopens_the_draft_instead_of_stacking_another() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "first pass");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);
    let rows = app.view().drafts[0].rows().unwrap().clone();

    press(&mut app, "e");
    assert_eq!(
        app.view().composer.unwrap().editor.text(),
        "first pass",
        "the composer reopens the draft it will replace"
    );
    replace_prompt(&mut app, "second pass");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    assert_eq!(app.view().drafts.len(), 1);
    assert_eq!(app.view().drafts[0].body, "second pass");
    assert_eq!(
        *app.view().drafts[0].rows().unwrap(),
        rows,
        "editing keeps the original span"
    );

    // Emptying a reopened draft is how it gets thrown away.
    press(&mut app, "e");
    replace_prompt(&mut app, "");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);
    assert!(app.view().drafts.is_empty());

    press(&mut app, "e");
    assert_eq!(app.view().status, "no draft here");
    assert!(app.view().composer.is_none());
}

/// `c` on a drafted line revises the draft; a selection is how a second one
/// gets stacked on the same line.
#[test]
fn c_on_a_drafted_line_reopens_the_draft() {
    let mut app = load();
    park_on_code(&mut app);

    press(&mut app, "c");
    replace_prompt(&mut app, "one");
    act(&mut app, &Action::CommitComment);

    press(&mut app, "c");
    assert_eq!(app.view().composer.unwrap().editor.text(), "one");
    replace_prompt(&mut app, "revised");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);
    assert_eq!(app.view().drafts.len(), 1);
    assert_eq!(app.view().drafts[0].body, "revised");

    press(&mut app, "V");
    press(&mut app, "c");
    replace_prompt(&mut app, "two");
    act(&mut app, &Action::CommitComment);
    assert_eq!(app.view().drafts.len(), 2);
}

#[test]
fn c_from_the_tree_writes_a_file_note() {
    let mut app = load();
    focus_pane(&mut app, Pane::Files);

    press(&mut app, "c");
    replace_prompt(&mut app, "whole file");
    act(&mut app, &Action::CommitComment);

    assert_eq!(app.view().drafts.len(), 1);
    assert!(app.view().drafts[0].is_file_level());
}

#[test]
fn d_discards_only_the_draft_under_the_cursor() {
    let mut app = load();
    park_on_code(&mut app);
    let first = app.view().cursor;

    press(&mut app, "c");
    replace_prompt(&mut app, "one");
    act(&mut app, &Action::CommitComment);

    move_to(&mut app, first + 1);
    press(&mut app, "c");
    replace_prompt(&mut app, "two");
    act(&mut app, &Action::CommitComment);
    assert_eq!(app.view().drafts.len(), 2);

    press(&mut app, "d");
    assert_eq!(app.view().status, "draft discarded");
    assert_eq!(app.view().drafts.len(), 1);
    assert_eq!(app.view().drafts[0].body, "one");

    move_to(&mut app, first + 1);
    press(&mut app, "d");
    assert_eq!(app.view().status, "no draft here");
    assert_eq!(app.view().drafts.len(), 1);
}

#[test]
fn the_submit_overlay_types_its_summary_and_tabs_the_verdict() {
    let mut app = load();
    press(&mut app, "s");

    let mut input = InputRouter::default();
    send(&mut input, &mut app, KeyCode::Tab.into());
    assert_eq!(app.view().submission.unwrap().event, ReviewEvent::Approve);
    send(&mut input, &mut app, KeyCode::BackTab.into());
    assert_eq!(app.view().submission.unwrap().event, ReviewEvent::Comment);

    // Plain keys belong to the summary, including ones bound in normal mode.
    press(&mut app, "ship it");
    assert_eq!(app.view().submission.unwrap().editor.text(), "ship it");
    assert_eq!(app.view().mode, Mode::Submit);

    // Shifted Enter breaks the line; the bare one sends.
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Enter, Modifiers::SHIFT),
    );
    assert_eq!(app.view().submission.unwrap().editor.text(), "ship it\n");

    // A typed summary is no cheaper to retype than a comment, so the first
    // escape only warns.
    send(&mut input, &mut app, KeyEvent::from(KeyCode::Escape));
    assert_eq!(app.view().mode, Mode::Submit);
    assert_eq!(app.view().status, "esc again to discard");

    send(&mut input, &mut app, KeyEvent::from(KeyCode::Escape));
    assert_eq!(app.view().mode, Mode::Normal);
    assert!(app.view().submission.is_none());

    press(&mut app, "s");
    replace_prompt(&mut app, "ship it");
    send(&mut input, &mut app, KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.view().mode, Mode::Normal, "enter sends the review");
    assert_eq!(app.view().in_flight, 1);
}

/// A draft is on screen before GitHub has taken it, so the gutter has to say
/// which of the two the reader is looking at.
#[test]
fn a_draft_reports_how_far_it_has_got() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "wip");
    act(&mut app, &Action::CommitComment);

    assert_eq!(
        app.view().drafts[0].sync,
        Sync::Creating { is_dirty: false }
    );
    assert_eq!(app.view().status, "saving draft…");

    let requests = take_requests(&mut app);
    let Request::AddThread { draft, .. } = requests[0] else {
        panic!("expected a draft request, got {:?}", requests[0]);
    };

    app.finish(Err(Failure::Draft(draft, "HTTP 422: nope".into())));
    assert_eq!(
        app.view().drafts[0].sync,
        Sync::Failed("HTTP 422: nope".into())
    );
    assert_eq!(
        app.view().drafts[0].body,
        "wip",
        "the writing is not thrown away"
    );
}

/// The first draft opens the pending review. A second sent beside it would open
/// a second review, so it waits for the id the first one comes back with.
#[test]
fn drafts_written_together_share_one_review() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "one");
    act(&mut app, &Action::CommitComment);

    let opening = take_requests(&mut app);
    assert_eq!(opening.len(), 1);

    let next = app.view().cursor + 1;
    move_to(&mut app, next);

    press(&mut app, "c");
    replace_prompt(&mut app, "two");
    act(&mut app, &Action::CommitComment);

    assert!(
        take_requests(&mut app).is_empty(),
        "the second waits for the review the first opens"
    );
    assert_eq!(app.view().drafts[1].sync, Sync::Queued);

    let Request::AddThread { draft, .. } = opening[0] else {
        panic!("expected a draft request");
    };
    app.finish(Ok(Sent::ThreadAdded {
        draft,
        review: "PRR_1".into(),
        comment: "PRRC_1".into(),
    }));

    let joining = take_requests(&mut app);
    assert!(matches!(
        joining.as_slice(),
        [Request::AddThread { thread, .. }]
            if matches!(&thread.parent, Parent::Review(_))
    ));
}

/// An edit that beats its own creation home has no comment id to name, so it
/// rides on that answer rather than being lost or sent to nothing.
#[test]
fn an_edit_before_the_creation_lands_follows_it() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "first");
    act(&mut app, &Action::CommitComment);

    let requests = take_requests(&mut app);
    let Request::AddThread { draft, .. } = requests[0] else {
        panic!("expected a draft request");
    };

    press(&mut app, "e");
    replace_prompt(&mut app, "revised");
    act(&mut app, &Action::CommitComment);

    assert_eq!(app.view().drafts[0].sync, Sync::Creating { is_dirty: true });
    assert!(
        take_requests(&mut app).is_empty(),
        "nothing to address it to"
    );

    app.finish(Ok(Sent::ThreadAdded {
        draft,
        review: "PRR_1".into(),
        comment: "PRRC_1".into(),
    }));

    assert_eq!(
        take_requests(&mut app),
        vec![Request::UpdateComment {
            draft,
            comment: "PRRC_1".into(),
            body: "revised".into(),
        }]
    );
}

/// Same for a discard: the comment has to exist before it can be dropped.
#[test]
fn a_discard_before_the_creation_lands_follows_it() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "nevermind");
    act(&mut app, &Action::CommitComment);

    let requests = take_requests(&mut app);
    let Request::AddThread { draft, .. } = requests[0] else {
        panic!("expected a draft request");
    };

    act(&mut app, &Action::DeleteDraft);
    assert_eq!(app.view().drafts[0].sync, Sync::Deleting);
    assert!(take_requests(&mut app).is_empty());

    app.finish(Ok(Sent::ThreadAdded {
        draft,
        review: "PRR_1".into(),
        comment: "PRRC_1".into(),
    }));

    assert_eq!(
        take_requests(&mut app),
        vec![Request::DeleteComment {
            draft,
            comment: "PRRC_1".into(),
        }]
    );

    app.finish(Ok(Sent::CommentDeleted(draft)));
    assert!(app.view().drafts.is_empty());
}

/// GitHub can answer the refetch a discard asks for before its own read side
/// has caught up, so the comment it just dropped is still in the payload.
/// Trusting it would put the draft back on screen.
#[test]
fn a_discarded_draft_does_not_come_back_from_a_stale_fetch() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "gone");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    let comment = app.view().drafts[0].remote.clone().unwrap();
    act(&mut app, &Action::DeleteDraft);
    let draft = match take_requests(&mut app).as_slice() {
        [Request::DeleteComment { draft, .. }] => *draft,
        other => panic!("expected one delete, got {other:?}"),
    };
    app.receive(AppMessage::Request(Ok(Sent::CommentDeleted(draft))));
    assert!(app.view().drafts.is_empty());

    let generation = app
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::FetchMeta { generation } => Some(generation),
            _ => None,
        })
        .expect("the discard asks for fresh metadata");
    app.receive(AppMessage::Meta {
        generation,
        outcome: Ok(Box::new(meta_with_pending(&comment, "gone"))),
    });
    assert!(
        app.view().drafts.is_empty(),
        "the discard outranks the lagging fetch"
    );
}

/// The screen is the newer of the two while a write is out, so a fetch that
/// predates it must not undo an edit in front of the user.
#[test]
fn a_fetch_does_not_overwrite_a_draft_still_saving() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "first");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    let comment = app.view().drafts[0].remote.clone().unwrap();
    press(&mut app, "e");
    replace_prompt(&mut app, "revised");
    act(&mut app, &Action::CommitComment);
    assert_eq!(app.view().drafts[0].sync, Sync::Updating);

    app.set_meta(meta_with_pending(&comment, "first"));

    assert_eq!(app.view().drafts.len(), 1);
    assert_eq!(app.view().drafts[0].body, "revised");
    assert_eq!(app.view().drafts[0].sync, Sync::Updating);
}

/// A refetch lands after every write. It rebuilds the drafts from what GitHub
/// reported, so a draft that keeps its comment has to keep the local id the
/// focus and a reopened composer address it by.
#[test]
fn a_refetch_keeps_the_focus_on_the_same_draft() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "first");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    let comment = app.view().drafts[0].remote.clone().unwrap();
    let focused = app.view().focused_card.cloned();
    assert_eq!(focused, Some(Card::Draft(app.view().drafts[0].id)));

    app.set_meta(meta_with_pending(&comment, "first"));

    assert_eq!(app.view().drafts.len(), 1);
    assert_eq!(
        app.view().focused_card,
        focused.as_ref(),
        "the cursor stays on the card"
    );
    assert_eq!(
        app.view().focused_card.cloned(),
        Some(Card::Draft(app.view().drafts[0].id))
    );
}

/// A draft is a card the cursor walks the same way it walks a conversation:
/// down onto it from the line it hangs under, and back off the top of it.
#[test]
fn the_cursor_walks_drafts_like_any_other_card() {
    let mut app = load();
    park_on_code(&mut app);
    let row = app.view().cursor;

    press(&mut app, "c");
    replace_prompt(&mut app, "a note");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    let card = app.view().focused_card.cloned().unwrap();
    press(&mut app, "k");
    assert!(app.view().focused_card.is_none(), "k steps off the card");
    assert_eq!(app.view().cursor, row);

    press(&mut app, "j");
    assert_eq!(app.view().focused_card, Some(&card), "j steps back onto it");

    act(&mut app, &Action::Activate);
    assert!(!app.view().is_card_open(&card));
}

/// `}` walks what a review still owes an answer to, and an unsent note of the
/// reader's own is the plainest example of one.
#[test]
fn jumping_between_comments_stops_on_drafts() {
    let mut app = load();
    park_on_code(&mut app);
    press(&mut app, "c");
    replace_prompt(&mut app, "a note");
    act(&mut app, &Action::CommitComment);
    settle(&mut app);

    let card = app.view().focused_card.cloned().unwrap();
    move_to(&mut app, 0);
    act(&mut app, &Action::LeaveThread);

    act(&mut app, &Action::NextComment(1, Threads::Open));
    assert_eq!(app.view().focused_card.cloned(), Some(card));
}

/// The fixture's metadata with one pending thread bolted on, standing in for a
/// fetch that still believes in a draft.
fn meta_with_pending(comment: &str, body: &str) -> prtui_core::Meta {
    let mut meta: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/meta.json")).unwrap();
    let pr = &mut meta["data"]["repository"]["pullRequest"];

    pr["pendingReview"] = serde_json::json!({ "nodes": [{ "id": "PRR_1" }] });
    let mut thread = pr["reviewThreads"]["nodes"][0].clone();
    thread["id"] = "PRRT_pending".into();
    thread["comments"]["nodes"] = serde_json::json!([{
        "id": comment,
        "state": "PENDING",
        "fullDatabaseId": null,
        "author": { "login": "tale" },
        "body": body,
        "createdAt": "now",
    }]);
    pr["reviewThreads"]["nodes"] = serde_json::json!([thread]);

    parse_meta(&serde_json::to_vec(&meta).unwrap()).unwrap()
}

/// The reference is a fixed-column table, so the columns have to be wide
/// enough for what the keymap and the command table actually hold.
#[test]
fn the_reference_fits_the_columns_it_is_drawn_in() {
    use prtui_tui::app::keymap::Reference;

    let app = load();
    for line in app.keymap().reference() {
        let Reference::Entry {
            keys,
            name,
            summary,
        } = line
        else {
            continue;
        };

        assert!(keys.chars().count() <= 18, "keys column: {keys}");
        assert!(name.chars().count() <= 19, "name column: {name}");
        assert!(summary.chars().count() <= 36, "summary column: {summary}");
    }
}

/// A search stays highlighted while the tree has the focus, and used to be
/// unclearable from there: escape asked "is a find live", `clear_find` asked
/// "which pane is this", and the two disagreed until the key did nothing.
#[test]
fn escape_clears_the_search_from_either_pane() {
    for pane in [Pane::Diff, Pane::Files] {
        let mut app = load();
        let mut input = search_for(&mut app, "cobra");
        send(&mut input, &mut app, KeyCode::Enter.into());
        act(&mut app, &Action::LeaveThread);
        focus_pane(&mut app, pane);
        assert!(app.view().search.is_some());

        send(&mut input, &mut app, KeyCode::Escape.into());
        assert!(
            app.view().search.is_none(),
            "one escape should clear it in {pane:?}"
        );
        assert!(!app.should_quit());
    }
}

/// With both live the pane decides the order, so the tree's own filter goes
/// first and the search survives to be cleared next.
#[test]
fn the_focused_pane_picks_which_find_clears_first() {
    // Filter first: the other order clears the search as the filter opens.
    let mut app = load();
    focus_pane(&mut app, Pane::Files);
    let mut input = InputRouter::default();
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('/'), Modifiers::NONE),
    );
    paste(&mut input, &mut app, "auth_check");
    send(&mut input, &mut app, KeyCode::Enter.into());

    let mut input = search_for(&mut app, "cobra");
    send(&mut input, &mut app, KeyCode::Enter.into());
    act(&mut app, &Action::LeaveThread);
    focus_pane(&mut app, Pane::Files);
    assert!(app.view().file_filter.is_some() && app.view().search.is_some());

    send(&mut input, &mut app, KeyCode::Escape.into());
    assert!(
        app.view().file_filter.is_none(),
        "the tree's own filter goes first"
    );
    assert!(app.view().search.is_some());

    send(&mut input, &mut app, KeyCode::Escape.into());
    assert!(app.view().search.is_none());
}

/// The diff keeps its highlights while the tree has the focus, so a filter
/// started after a search used to open over a screen still lit by it.
#[test]
fn filtering_the_tree_drops_a_search_left_in_the_diff() {
    let mut app = load();
    let mut input = search_for(&mut app, "cobra");
    send(&mut input, &mut app, KeyCode::Enter.into());
    act(&mut app, &Action::LeaveThread);

    send(&mut input, &mut app, KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.view().pane, Pane::Files);
    assert!(app.view().search.is_some(), "tabbing alone leaves it alone");

    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('/'), Modifiers::NONE),
    );
    assert_eq!(app.view().mode, Mode::Filter);
    assert!(
        app.view().search.is_none(),
        "`/` in the tree clears the search"
    );
}

/// The reverse does not hold: a filter is the set of files being reviewed, not
/// decoration, so searching inside one of them keeps it.
#[test]
fn searching_a_file_keeps_the_tree_filtered() {
    let mut app = load();
    focus_pane(&mut app, Pane::Files);

    let mut input = InputRouter::default();
    send(
        &mut input,
        &mut app,
        KeyEvent::new(KeyCode::Char('/'), Modifiers::NONE),
    );
    paste(&mut input, &mut app, "auth_check");
    send(&mut input, &mut app, KeyCode::Enter.into());
    assert!(app.view().file_filter.is_some());

    let mut input = search_for(&mut app, "cobra");
    send(&mut input, &mut app, KeyCode::Enter.into());

    assert!(
        app.view().file_filter.is_some(),
        "the filtered set survives"
    );
    assert!(app.view().search.is_some());
}

fn commit_log() -> prtui_core::CommitLog {
    let commit = |oid: &str, parent: &str, title: &str| prtui_core::Commit {
        oid: oid.into(),
        parent: Some(parent.into()),
        title: title.into(),
        author: "tale".into(),
        authored_at: "2026-09-24T10:00:00Z".into(),
    };

    prtui_core::CommitLog {
        commits: vec![
            commit("aaaaaaa1", "base0000", "first"),
            commit("bbbbbbb2", "aaaaaaa1", "second"),
            commit("ccccccc3", "bbbbbbb2", "third"),
        ],
        last_reviewed: Some("aaaaaaa1".into()),
    }
}

fn open_commits(app: &mut App) {
    press(app, "L");
    let generation = app
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::FetchCommits { generation } => Some(generation),
            _ => None,
        })
        .expect("opening the panel fetches the commits");
    app.receive(AppMessage::Commits {
        generation,
        outcome: Ok(Box::new(commit_log())),
    });
}

fn requested_range(app: &mut App) -> (u64, String, String) {
    app.take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::FetchRange {
                generation,
                base,
                head,
            } => Some((generation, base.to_string(), head.to_string())),
            _ => None,
        })
        .expect("a pick asks for its files")
}

fn one_file(path: &str) -> prtui_core::ChangedFile {
    prtui_core::ChangedFile {
        path: path.into(),
        previous_path: None,
        status: "modified".into(),
        additions: 1,
        deletions: 0,
        lines: prtui_core::parse_patch("@@ -1,1 +1,2 @@\n one\n+two\n"),
    }
}

#[test]
fn a_picked_commit_replaces_the_diff_until_all_changes_is_picked() {
    let mut app = load();
    let files = app.view().files.len();
    open_commits(&mut app);
    assert_eq!(app.view().mode, Mode::Commits);

    // All changes, since review, a blank, the heading, then the commits.
    press(&mut app, "5j");
    act(&mut app, &Action::Activate);
    let (generation, base, head) = requested_range(&mut app);
    assert_eq!((base.as_str(), head.as_str()), ("aaaaaaa1", "bbbbbbb2"));
    assert_eq!(app.view().mode, Mode::Normal);

    app.receive(AppMessage::Range {
        generation,
        outcome: Ok(vec![one_file("src/second.rs")]),
    });
    assert_eq!(app.view().files.len(), 1);
    assert_eq!(app.view().scope_label(), Some("bbbbbbb"));
    assert!(app.view().threads_by_path.is_empty());

    park_on_code(&mut app);
    press(&mut app, "c");
    assert_eq!(app.view().mode, Mode::Normal);
    assert!(app.view().status.contains("read-only"));

    open_commits(&mut app);
    press(&mut app, "gg");
    act(&mut app, &Action::Activate);
    assert_eq!(app.view().files.len(), files);
    assert_eq!(app.view().scope_label(), None);
    assert!(!app.view().threads_by_path.is_empty());
}

#[test]
fn a_range_runs_from_the_parent_of_its_first_commit_to_its_last() {
    let mut app = load();
    open_commits(&mut app);

    press(&mut app, "4jv2j");
    act(&mut app, &Action::Activate);

    let (_, base, head) = requested_range(&mut app);
    assert_eq!((base.as_str(), head.as_str()), ("base0000", "ccccccc3"));
}

#[test]
fn since_review_diffs_the_reviewed_commit_against_head() {
    let mut app = load();
    let head = app.view().pr.unwrap().head_oid.to_string();
    open_commits(&mut app);

    press(&mut app, "j");
    act(&mut app, &Action::Activate);

    let (_, base, to) = requested_range(&mut app);
    assert_eq!((base.as_str(), to.as_str()), ("aaaaaaa1", head.as_str()));
}

#[test]
fn a_superseded_pick_is_dropped_when_it_lands() {
    let mut app = load();
    let files = app.view().files.len();
    open_commits(&mut app);
    press(&mut app, "4j");
    act(&mut app, &Action::Activate);
    let (first, ..) = requested_range(&mut app);

    open_commits(&mut app);
    press(&mut app, "5j");
    act(&mut app, &Action::Activate);
    let (second, ..) = requested_range(&mut app);

    assert!(!app.receive(AppMessage::Range {
        generation: first,
        outcome: Ok(vec![one_file("src/first.rs")]),
    }));
    assert_eq!(app.view().files.len(), files);

    app.receive(AppMessage::Range {
        generation: second,
        outcome: Ok(vec![one_file("src/second.rs")]),
    });
    assert_eq!(&*app.view().files[0].path, "src/second.rs");
}

fn page(app: &App) -> std::sync::Arc<prtui_tui::layout::conversation::Rows> {
    layout_of(app)
        .conversation
        .expect("the conversation page is open")
}

fn rows_of(
    page: &prtui_tui::layout::conversation::Rows,
    entry: &prtui_tui::layout::conversation::Entry,
) -> usize {
    (0..page.len())
        .filter(|&row| page.entry_at(row) == Some(entry))
        .count()
}

#[test]
fn the_conversation_tab_pins_the_description_above_the_newest_entry() {
    use prtui_tui::layout::conversation::Entry;

    let mut app = load();
    press(&mut app, "1gt");

    let page = page(&app);
    let view = app.view();
    let entries = page.entries();
    assert_eq!(
        entries.first(),
        Some(&Entry::Description(view.pr.unwrap().id.clone()))
    );

    let at = |entry: &Entry| -> String {
        let id = entry.id();
        match entry {
            Entry::Comment(_) => view
                .discussion
                .iter()
                .find(|comment| comment.id == *id)
                .map(|comment| comment.created_at.clone()),
            Entry::Review(_) => view
                .reviews()
                .iter()
                .find(|review| review.id == *id)
                .map(|review| review.submitted_at.clone()),
            Entry::Thread(_) => view
                .pr_threads()
                .find(|thread| thread.id == *id)
                .map(|thread| thread.comments[0].created_at.clone()),
            Entry::Event(_) => view
                .events()
                .iter()
                .find(|event| event.id == *id)
                .map(|event| event.created_at.clone()),
            Entry::Description(_) => None,
        }
        .unwrap_or_else(|| panic!("{entry:?} is not in the pull request"))
    };
    // A thread under its review goes with the review rather than its own
    // date.
    let is_nested = |entry: &Entry| {
        let Entry::Thread(id) = entry else {
            return false;
        };
        view.pr_threads().any(|thread| {
            thread.id == *id
                && thread.comments[0].review.as_ref().is_some_and(|review| {
                    view.reviews().iter().any(|listed| listed.id == *review)
                })
        })
    };
    let dates: Vec<String> = entries[1..]
        .iter()
        .filter(|entry| !is_nested(entry))
        .map(at)
        .collect();
    assert!(dates.is_sorted_by(|a, b| a >= b), "{dates:?}");

    let said = entries[1..]
        .iter()
        .filter(|entry| !matches!(entry, Entry::Event(_)))
        .count();
    let total = view.discussion.len()
        + view.reviews().len()
        + view.pr_threads().count();
    assert_eq!(said, total, "{entries:?}");
}

#[test]
fn events_stack_and_commits_pushed_together_read_as_one_push() {
    use prtui_core::{Event, EventKind, PushedCommit};
    use prtui_tui::layout::conversation::Entry;

    let push = |id: &str, at: &str, oid: &str| Event {
        id: id.into(),
        actor: "alice".to_owned(),
        created_at: at.to_owned(),
        kind: EventKind::Commits {
            count: 1,
            commits: vec![PushedCommit {
                oid: oid.to_owned(),
                title: format!("commit {oid}"),
            }],
        },
    };
    let mut meta = parse_meta(include_bytes!("fixtures/meta.json")).unwrap();
    meta.events = vec![
        push("first", "2024-06-01T10:00:00Z", "aaa1111"),
        push("second", "2024-06-01T10:05:00Z", "bbb2222"),
        Event {
            id: "label".into(),
            actor: "bob".to_owned(),
            created_at: "2024-06-01T11:00:00Z".to_owned(),
            kind: EventKind::Other("added the bug label".to_owned()),
        },
    ];
    let mut app = load();
    app.set_meta(meta);
    press(&mut app, "1gt");

    let rows = page(&app);
    assert_eq!(
        rows.entries()[1..3],
        [Entry::Event("label".into()), Entry::Event("second".into())]
    );

    let text = |row: usize| -> String {
        rows.get(row)
            .unwrap()
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    };
    let push = Entry::Event("second".into());
    let start = (0..rows.len())
        .find(|&row| rows.entry_at(row) == Some(&push))
        .unwrap();
    assert_eq!(
        rows.entry_at(start - 1),
        Some(&Entry::Event("label".into()))
    );
    assert!(
        text(start).contains("@alice added 2 commits"),
        "{}",
        text(start)
    );
    assert!(text(start + 1).contains("aaa1111 commit aaa1111"));
    assert!(text(start + 2).contains("bbb2222 commit bbb2222"));

    go_to_entry(&mut app, &push);
    press(&mut app, "za");
    assert_eq!(rows_of(&page(&app), &push), 1);
}

#[test]
fn a_thread_sits_under_the_review_that_started_it() {
    use prtui_tui::layout::conversation::Entry;

    let mut app = load();
    press(&mut app, "1gt");

    let review = Entry::Review("PRR_2".into());
    let nested = Entry::Thread("PRRT_kwDODKw3uc48RxjH".into());
    let standalone = Entry::Thread("PRRT_kwDODKw3uc48Rk4m".into());
    let position = |app: &App, entry: &Entry| {
        page(app)
            .entries()
            .iter()
            .position(|listed| listed == entry)
    };
    let indent = |app: &App, entry: &Entry| {
        let page = page(app);
        (0..page.len())
            .find(|&row| page.entry_at(row) == Some(entry))
            .map(|row| page.get(row).unwrap().indent)
    };
    assert_eq!(
        position(&app, &nested),
        position(&app, &review).map(|at| at + 1)
    );
    assert!(indent(&app, &nested) > indent(&app, &review));
    assert_eq!(indent(&app, &standalone), indent(&app, &review));

    go_to_entry(&mut app, &review);
    press(&mut app, "za");
    assert_eq!(position(&app, &nested), None);
    press(&mut app, "za");
    assert!(position(&app, &nested).is_some());
}

#[test]
fn the_conversation_tab_walks_every_row_and_leaves_the_files_tab_as_it_was() {
    let mut app = load();
    press(&mut app, "jjj");
    let (cursor, scroll) = (app.view().cursor, app.view().diff_scroll);

    press(&mut app, "1gt");
    assert_eq!(app.view().tab(), Tab::Conversation);

    let len = page(&app).len();
    for row in 1..len {
        press(&mut app, "j");
        assert_eq!(app.view().conversation_cursor().index, row);
    }
    press(&mut app, "j");
    assert_eq!(app.view().conversation_cursor().index, len - 1);

    send(
        &mut InputRouter::default(),
        &mut app,
        KeyCode::Escape.into(),
    );
    assert_eq!(app.view().tab(), Tab::Conversation);

    press(&mut app, "2gt");
    assert_eq!(app.view().tab(), Tab::Files);
    assert_eq!(
        (app.view().cursor, app.view().diff_scroll),
        (cursor, scroll)
    );
}

#[test]
fn tabs_cycle_both_ways_and_wrap() {
    let mut app = load();
    let shift_tab = |app: &mut App| {
        send(&mut InputRouter::default(), app, KeyCode::BackTab.into());
    };
    assert_eq!(app.view().tab(), Tab::Files);

    shift_tab(&mut app);
    assert_eq!(app.view().tab(), Tab::Conversation);
    shift_tab(&mut app);
    assert_eq!(app.view().tab(), Tab::Files);
    press(&mut app, "gT");
    assert_eq!(app.view().tab(), Tab::Conversation);

    // `K` opened the summary panel the conversation tab replaced.
    press(&mut app, "2gt");
    press(&mut app, "K");
    assert_eq!(app.view().tab(), Tab::Conversation);

    // A count names the tab rather than repeating the step, as in Vim.
    press(&mut app, "2gt");
    assert_eq!(app.view().tab(), Tab::Files);
    press(&mut app, "1gt");
    assert_eq!(app.view().tab(), Tab::Conversation);
}

#[test]
fn entries_fold_to_their_header_and_settled_threads_start_folded() {
    use prtui_tui::layout::conversation::Entry;

    let mut app = load();
    press(&mut app, "1gt");

    press(&mut app, "}");
    let header = app.view().conversation_cursor().index;
    let entry = page(&app).entry_at(header).cloned().unwrap();
    assert_eq!(page(&app).entries()[1], entry);
    let open = rows_of(&page(&app), &entry);
    assert!(open > 1, "{entry:?} starts folded");

    send(&mut InputRouter::default(), &mut app, KeyCode::Enter.into());
    assert_eq!(rows_of(&page(&app), &entry), 1);
    assert_eq!(app.view().conversation_cursor().index, header);

    press(&mut app, "za");
    assert_eq!(rows_of(&page(&app), &entry), open);

    // A resolved thread folds the way it does in the diff, and opening it on
    // the page opens it there too.
    let resolved = app
        .view()
        .pr_threads()
        .find(|thread| thread.is_resolved)
        .unwrap()
        .id
        .clone();
    let thread = Entry::Thread(resolved.clone());
    assert_eq!(rows_of(&page(&app), &thread), 1);

    let row = (0..page(&app).len())
        .find(|&row| page(&app).entry_at(row) == Some(&thread))
        .unwrap();
    press(&mut app, "gg");
    for _ in 0..row {
        press(&mut app, "j");
    }
    press(&mut app, "zo");
    assert!(rows_of(&page(&app), &thread) > 1);
    assert!(app.view().is_card_open(&Card::Thread(resolved)));
}

#[test]
fn enter_on_a_details_summary_opens_it_on_the_conversation_tab() {
    use prtui_tui::layout::conversation::Entry;

    let mut app = load();
    let mut meta = parse_meta(include_bytes!("fixtures/meta.json")).unwrap();
    meta.pr.body =
        "<details>\n<summary>Prompt</summary>\n\nhidden\n\n</details>".into();
    let description = Entry::Description(meta.pr.id.clone());
    app.set_meta(meta);
    press(&mut app, "1gt");

    let closed = rows_of(&page(&app), &description);
    press(&mut app, "j");
    send(&mut InputRouter::default(), &mut app, KeyCode::Enter.into());
    assert_eq!(rows_of(&page(&app), &description), closed + 1);

    send(&mut InputRouter::default(), &mut app, KeyCode::Enter.into());
    assert_eq!(rows_of(&page(&app), &description), closed);
}

#[test]
fn the_conversation_tab_shows_what_a_refetch_brings() {
    let mut app = load();
    press(&mut app, "1gt");
    let shows = |app: &App, text: &str| {
        let page = page(app);
        (0..page.len()).any(|row| {
            page.get(row).is_some_and(|row| {
                row.spans.iter().any(|span| span.content.contains(text))
            })
        })
    };
    assert!(!shows(&app, "Edited after the fact"));

    let mut meta = parse_meta(include_bytes!("fixtures/meta.json")).unwrap();
    meta.discussion[0].body = "Edited after the fact".into();
    app.set_meta(meta);

    assert!(shows(&app, "Edited after the fact"));
}

#[test]
fn the_conversation_tab_fetches_the_summary_its_sidebar_shows_once() {
    let mut app = load();
    app.take_effects();
    let fetches = |app: &mut App| {
        app.take_effects()
            .into_iter()
            .filter(|effect| matches!(effect, Effect::FetchSummary { .. }))
            .count()
    };

    press(&mut app, "1gt");
    assert_eq!(fetches(&mut app), 1);

    press(&mut app, "2gt");
    press(&mut app, "1gt");
    assert_eq!(fetches(&mut app), 0, "the first fetch is still on its way");
}

fn go_to_entry(app: &mut App, wanted: &prtui_tui::layout::conversation::Entry) {
    press(app, "gg");
    for _ in 0..page(app).entries().len() {
        let at = app.view().conversation_cursor().index;
        if page(app).entry_at(at) == Some(wanted) {
            return;
        }
        press(app, "}");
    }

    panic!("{wanted:?} is not on the conversation tab");
}

#[test]
fn links_from_the_conversation_tab_reach_each_kind_of_entry() {
    use prtui_tui::layout::conversation::Entry;

    let mut app = load();
    press(&mut app, "1gt");
    app.take_effects();

    press(&mut app, "y");
    assert_eq!(errand(&mut app), Errand::Copy(Link::PullRequest));

    go_to_entry(&mut app, &Entry::Comment("IC_kwDOAAAAAM6XXXX1".into()));
    press(&mut app, "y");
    assert_eq!(
        errand(&mut app),
        Errand::Copy(Link::Discussion("2145678901".into()))
    );

    go_to_entry(&mut app, &Entry::Review("PRR_1".into()));
    press(&mut app, "gx");
    assert_eq!(
        errand(&mut app),
        Errand::Open(Link::Review("2015555".into()))
    );

    go_to_entry(&mut app, &Entry::Thread("PRRT_kwDODKw3uc48RxjH".into()));
    press(&mut app, "y");
    assert_eq!(
        errand(&mut app),
        Errand::Copy(Link::Comment("1583153998".into()))
    );
}

#[test]
fn a_thread_on_the_conversation_tab_opens_in_the_diff_and_resolves() {
    use prtui_tui::layout::conversation::Entry;

    let id = "PRRT_kwDODKw3uc48RxjH";
    let mut app = load();
    press(&mut app, "1gt");
    go_to_entry(&mut app, &Entry::Thread(id.into()));
    app.take_effects();

    press(&mut app, "R");
    assert!(matches!(
        take_requests(&mut app).as_slice(),
        [Request::Resolve { thread_id, is_resolved: true }] if &**thread_id == id
    ));

    let path = app
        .view()
        .pr_threads()
        .find(|thread| &*thread.id == id)
        .unwrap()
        .path
        .clone();
    press(&mut app, "gd");
    assert_eq!(app.view().tab(), Tab::Files);
    assert_eq!(focused_thread(&app), Some(id));
    assert_eq!(app.current_file().unwrap().path, path);
}

#[test]
fn the_conversation_tab_ignores_the_commits_the_diff_is_narrowed_to() {
    let mut app = load();
    open_commits(&mut app);
    press(&mut app, "5j");
    act(&mut app, &Action::Activate);
    let (generation, _, _) = requested_range(&mut app);
    app.receive(AppMessage::Range {
        generation,
        outcome: Ok(vec![one_file("src/second.rs")]),
    });

    press(&mut app, "1gt");
    press(&mut app, "}");
    assert!(app.view().conversation_cursor().index > 0);
    assert!(
        !app.view().status.contains("read-only"),
        "{}",
        app.view().status
    );
}

#[test]
fn a_new_comment_on_the_conversation_tab_goes_to_the_pull_request() {
    let mut app = load();
    press(&mut app, "1gt");
    app.take_effects();

    press(&mut app, "C");
    assert_eq!(app.view().mode, Mode::Insert);
    assert!(matches!(
        app.view().composer.map(|composer| &composer.target),
        Some(Target::Conversation)
    ));
    replace_prompt(&mut app, "ship it");
    act(&mut app, &Action::CommitComment);

    assert_eq!(
        take_requests(&mut app),
        vec![Request::Comment {
            body: "ship it".into()
        }]
    );
    assert_eq!(app.view().tab(), Tab::Conversation);
    app.finish(Ok(Sent::Comment));
    assert_eq!(app.view().status, "comment posted");
}

#[test]
fn c_on_the_conversation_tab_quotes_an_entry_and_replies_to_a_thread() {
    use prtui_tui::layout::conversation::Entry;

    let mut app = load();
    press(&mut app, "1gt");
    app.take_effects();

    go_to_entry(&mut app, &Entry::Comment("IC_kwDOAAAAAM6XXXX1".into()));
    press(&mut app, "c");
    assert_eq!(
        app.view().composer.map(|composer| composer.editor.text()),
        Some(
            "> Held off on tests here because `IsAuthCheckEnabled` has none \
             to\n> extend yet. Worth a follow-up.\n\n"
                .to_owned()
        )
    );

    // Saving the quote alone would post nothing of the reader's own.
    act(&mut app, &Action::CommitComment);
    assert!(take_requests(&mut app).is_empty());
    assert_eq!(app.view().status, "empty comment discarded");

    let id = "PRRT_kwDODKw3uc48RxjH";
    go_to_entry(&mut app, &Entry::Thread(id.into()));
    press(&mut app, "c");
    replace_prompt(&mut app, "agreed");
    act(&mut app, &Action::CommitComment);

    let thread = app
        .view()
        .pr_threads()
        .find(|thread| &*thread.id == id)
        .unwrap()
        .clone();
    assert_eq!(
        take_requests(&mut app),
        vec![Request::Reply {
            in_reply_to: thread.reply_target().unwrap(),
            body: "agreed".into(),
        }]
    );
}

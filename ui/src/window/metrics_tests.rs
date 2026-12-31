use crate::daemon::fake::AnswerMetrics;
use egregore_client::{MetricsAnswer, MetricsQuery, MetricsValue};

/// The Metrics page in a real window, over a daemon that answers each query with rows for the columns it selects.
struct MetricsPage<'a> {
    view: gpui::Entity<super::AppWindow>,
    daemon: FakeDaemon,
    cx: &'a mut gpui::VisualTestContext,
}

const METRICS_WIDTH: f32 = 1400.;

/// Returns answers by query from a JSON object, whose keys are `<sql>\n<since>\n<project>` with nothing for a missing
/// value, and whose values have `columns` and `rows`.
fn sample_metrics(file: &std::path::Path) -> AnswerMetrics {
    let samples: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    Box::new(move |MetricsQuery { sql, since, project }| {
        let key = format!("{sql}\n{}\n{}", since.as_deref().unwrap_or_default(), project.as_deref().unwrap_or_default());
        let sample = samples.get(&key).ok_or(format!("There is no sample for {key}"))?;
        let texts = |value: &serde_json::Value| value.as_array().unwrap().clone();
        Ok(MetricsAnswer {
            columns: texts(&sample["columns"]).iter().map(|column| column.as_str().unwrap().to_owned()).collect(),
            rows: texts(&sample["rows"]).iter().map(|row| texts(row).iter().map(sample_value).collect()).collect(),
            cut_short: false,
        })
    })
}

fn sample_value(value: &serde_json::Value) -> MetricsValue {
    match value {
        serde_json::Value::Null => MetricsValue::Null,
        serde_json::Value::String(text) => MetricsValue::Text(text.clone()),
        number => number.as_i64().map_or_else(|| MetricsValue::Real(number.as_f64().unwrap()), MetricsValue::Integer),
    }
}

/// Answers a query with two rows that fit the columns in its first line. A query for `nope` fails.
fn answer_by_columns(query: &MetricsQuery) -> Result<MetricsAnswer, String> {
    if query.sql.contains("nope") {
        return Err("no such column: nope\nin select nope".into());
    }
    let today = jiff::ZonedDateTime::now().date().to_string();
    let selected = query.sql.lines().next().unwrap().trim_start_matches("select ");
    let columns: Vec<String> = selected
        .split(" from ")
        .next()
        .unwrap()
        .split(", ")
        .map(|column| column.rsplit([' ', '.']).next().unwrap().to_owned())
        .collect();
    let value = |column: &String, row: i64| match column.as_str() {
        "day" if query.sql.contains("min(day)") => MetricsValue::Text("2026-01-02".into()),
        "day" => MetricsValue::Text(today.clone()),
        "project" => MetricsValue::Text(["acme", "zeta"][usize::try_from(row).unwrap()].into()),
        "harness" => MetricsValue::Text(["claude", "pi"][usize::try_from(row).unwrap()].into()),
        text if NAME_COLUMNS.contains(&text) => MetricsValue::Text(format!("{text}-{row}")),
        _ => MetricsValue::Integer(40 + row),
    };
    let rows = (0..2).map(|row| columns.iter().map(|column| value(column, row)).collect()).collect();
    Ok(MetricsAnswer { columns, rows, cut_short: false })
}

const NAME_COLUMNS: [&str; 11] =
    ["skill", "agent", "issue", "pull_request", "title", "model", "tool", "review", "result", "answered_by", "answer"];

fn metrics_file(path: &str) -> std::path::PathBuf {
    crate::mods::app_dir().join(path)
}

fn metrics_charts(path: &str) -> Vec<String> {
    let text = std::fs::read_to_string(metrics_file(path)).unwrap();
    let read: serde_json::Value = serde_json::from_str(&text).unwrap();
    read["charts"].as_array().unwrap().iter().map(|chart| chart["title"].as_str().unwrap().to_owned()).collect()
}

const USAGE_COPY: &str = "dashboards/metrics/usage.json";
const USAGE_TITLES: [&str; 5] = [
    "Tokens written",
    "Share of tokens read from cache",
    "Tokens written per day",
    "Tokens written by model",
    "Tokens written by agent",
];

impl<'a> MetricsPage<'a> {
    fn open(cx: &'a mut gpui::TestAppContext) -> Self {
        let mut daemon = FakeDaemon::default();
        daemon.answers().answer_metrics = Some(Box::new(answer_by_columns));
        daemon.start();
        Self::open_with(cx, daemon)
    }

    fn open_with(cx: &'a mut gpui::TestAppContext, daemon: FakeDaemon) -> Self {
        let (view, cx) = open_inbox_page(cx, "Metrics");
        let mut page = Self { view, daemon, cx };
        page.until("the charts", |page| page.nth("edit-chart-", 0).is_some());
        page
    }

    fn text(&mut self) -> String {
        text_of_the_mods(&self.view, self.cx)
    }

    #[track_caller]
    fn until(&mut self, wanted: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            tick(self.cx);
            if done(self) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "still waiting for {wanted} in:\n{}", self.text());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[track_caller]
    fn shows(&mut self, text: &str) {
        self.until(text, |page| page.text().contains(text));
    }

    #[track_caller]
    fn hides(&mut self, id: &str) {
        once_gone(self.cx, id);
    }

    /// Clicks the element with this id once two draws in a row have it in the same place.
    #[track_caller]
    fn press(&mut self, id: &str) {
        let mut last = None;
        self.until(id, |page| is_still(&mut last, drawn(page.cx, id)));
        click(self.cx, id);
        tick(self.cx);
    }

    /// Returns the id of the element `n` from the top, and from the left in a row, of those whose id is `prefix` and a
    /// number.
    fn nth(&mut self, prefix: &str, n: usize) -> Option<String> {
        let ids = (1..200).map(|id| format!("{prefix}{id}"));
        let mut found: Vec<_> = ids.filter_map(|id| Some((drawn(self.cx, &id)?.origin, id))).collect();
        found.sort_by(|(a, _), (b, _)| (a.y, a.x).partial_cmp(&(b.y, b.x)).unwrap());
        found.into_iter().nth(n).map(|(_, id)| id)
    }

    #[track_caller]
    fn press_nth(&mut self, prefix: &str, n: usize) {
        let id = self.nth(prefix, n).unwrap();
        self.press(&id);
    }

    #[track_caller]
    fn write(&mut self, id: &str, text: &str) {
        self.press(id);
        self.cx.simulate_keystrokes("secondary-a");
        self.cx.simulate_input(text);
        tick(self.cx);
    }

    #[track_caller]
    fn save(&mut self) {
        once_drawn(self.cx, "metrics-editor");
        self.until("the save", |page| {
            // Do not wait for the button to be drawn again: an earlier click can close the editor by then.
            if let Some(button) = drawn(page.cx, "metrics-save") {
                page.cx.simulate_click(button.center(), gpui::Modifiers::default());
            }
            // The undo bar does not show that the save is over, because the change before it can still have one.
            drawn(page.cx, "metrics-editor").is_none()
        });
    }

    /// Returns the queries with parameters that the daemon got from the one at `from` on, once there are `count`.
    fn asked(&mut self, from: usize, count: usize) -> Vec<String> {
        let read = |page: &Self| {
            let asked = page.daemon.answers().asked.clone();
            asked.into_iter().filter(|asked| asked.starts_with("metrics ") && asked.contains(":since")).skip(from).collect::<Vec<_>>()
        };
        self.until(&format!("{count} queries"), |page| read(page).len() >= count);
        read(self)
    }

    fn resize(&mut self, width: f32) {
        self.cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(1000.)));
        tick(self.cx);
    }
}

#[test]
fn the_metrics_page_is_between_archons_and_config_and_opens_on_usage() {
    with_a_runtime_dir("metrics_opens");
}

#[gpui::test]
fn metrics_opens(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_opens") {
        return;
    }
    // Execute
    let mut page = MetricsPage::open(cx);
    page.shows("Tokens written by agent");

    // Assert
    let order = |name: &str| {
        let manifest = std::fs::read_to_string(metrics_file(&format!("mods/{name}/mod.json"))).unwrap();
        serde_json::from_str::<serde_json::Value>(&manifest).unwrap()["page"]["order"].as_u64().unwrap()
    };
    assert!(["archons", "metrics", "config"].map(order).is_sorted());
    let tabs = ["usage", "issues", "skills"].map(|name| drawn(page.cx, &format!("dashboard-metrics/{name}.json")).unwrap().left());
    assert!(tabs.is_sorted());
}

#[test]
fn the_range_and_the_project_reach_every_query() {
    with_a_runtime_dir("metrics_filters");
}

#[gpui::test]
fn metrics_filters(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_filters") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    page.asked(0, 5);

    // Execute
    page.press("range-0");
    let from = page.asked(0, 10).len();
    page.press("metrics-project");
    page.press("metrics-project-option-1");
    // The page drops the queries that it has not asked yet when a filter changes again.
    page.asked(from, 5);
    page.press("range-7");
    let asked = page.asked(from, 10);

    // Assert
    let since = jiff::ZonedDateTime::now().date() - jiff::Span::new().days(6);
    let wanted = format!("since Some(\"{since}\") project Some(\"acme\")");
    let last = &asked[asked.len() - 5..];
    assert!(last.iter().all(|asked| asked.ends_with(&wanted)), "{last:#?}");
}

#[test]
fn a_chart_added_in_the_editor_is_in_the_dashboards_file() {
    with_a_runtime_dir("metrics_adds_a_chart");
}

#[gpui::test]
fn metrics_adds_a_chart(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_adds_a_chart") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);

    // Execute: the title has the keyboard when the editor opens.
    page.press("add-chart");
    page.until("the editor", |page| drawn(page.cx, "metrics-editor").is_some());
    page.cx.simulate_keystrokes("secondary-a");
    page.cx.simulate_input("Calls by tool");
    page.press("metrics-type-bars");
    page.press("metrics-table");
    page.press("metrics-table-option-3");
    page.hides("metrics-options");
    page.shows("Tool calls");
    let chart = page.nth("bars-chart-", 2).unwrap();
    let list = drawn(page.cx, "metrics-charts").unwrap();
    assert!(drawn(page.cx, &chart).unwrap().bottom() <= list.bottom(), "the new chart is below the screen");
    page.save();

    // Assert
    let titles = metrics_charts(USAGE_COPY);
    assert_eq!(titles[..5], USAGE_TITLES);
    assert_eq!(titles[5..], ["Calls by tool"]);
}

#[test]
fn undo_puts_back_an_added_a_saved_and_a_removed_chart() {
    with_a_runtime_dir("metrics_undoes");
}

#[gpui::test]
fn metrics_undoes(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_undoes") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    let has_no_copy = |page: &mut MetricsPage| {
        page.hides("remove-dashboard");
        assert!(!metrics_file(USAGE_COPY).exists());
    };

    // Execute and assert: each change makes the person's copy, and its undo deletes it.
    page.press("add-chart");
    page.save();
    page.shows("Added New chart");
    assert_eq!(metrics_charts(USAGE_COPY).len(), 6);
    page.press("metrics-undo");
    has_no_copy(&mut page);

    page.press_nth("edit-chart-", 0);
    page.write("metrics-title", "Written");
    page.save();
    page.shows("Saved Written");
    assert_eq!(metrics_charts(USAGE_COPY)[0], "Written");
    page.press("metrics-undo");
    has_no_copy(&mut page);

    page.press_nth("edit-chart-", 0);
    page.press("metrics-remove");
    page.shows("Removed Tokens written");
    assert_eq!(metrics_charts(USAGE_COPY), USAGE_TITLES[1..]);
    page.press("metrics-undo");
    has_no_copy(&mut page);
}

#[test]
fn the_undo_bar_of_a_dashboard_stands_in_the_middle_of_the_window_and_its_line_drains() {
    with_a_runtime_dir("metrics_undo_bar");
}

#[gpui::test]
fn metrics_undo_bar(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_undo_bar") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    page.press_nth("edit-chart-", 0);

    // Execute
    page.press("metrics-remove");

    // Assert
    page.until("a part of the line", |page| {
        let line = drawn(page.cx, "metrics-undo-drain-1").map(|line| line.size.width);
        let bar = drawn(page.cx, "metrics-undo-bar").map(|bar| bar.size.width);
        line.zip(bar).is_some_and(|(line, bar)| line > gpui::px(0.) && line < bar)
    });
    let window = page.cx.update(|window, _| window.viewport_size());
    let bar = drawn(page.cx, "metrics-undo-bar").unwrap();
    assert!((bar.center().x - window.width / 2.).abs() <= gpui::px(1.), "{bar:?} in {window:?}");
    assert!((window.height - bar.bottom() - gpui::px(22.)).abs() <= gpui::px(1.), "{bar:?} in {window:?}");
}

#[test]
fn an_edited_shipped_dashboard_is_saved_as_a_copy_and_can_be_restored() {
    with_a_runtime_dir("metrics_restores");
}

#[gpui::test]
fn metrics_restores(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_restores") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    let shipped = std::fs::read_to_string(metrics_file("mods/metrics/dashboards/usage.json")).unwrap();
    assert!(!page.text().contains("Restore the original"));

    // Execute
    page.press_nth("edit-chart-", 0);
    page.write("metrics-title", "Written");
    page.save();
    page.shows("Restore the original");
    let was_copied = metrics_file(USAGE_COPY).exists();
    page.cx.executor().advance_clock(std::time::Duration::from_secs(8));
    page.hides("metrics-undo");
    page.press("remove-dashboard");
    page.hides("remove-dashboard");

    // Assert
    assert!(was_copied && !metrics_file(USAGE_COPY).exists());
    assert_eq!(std::fs::read_to_string(metrics_file("mods/metrics/dashboards/usage.json")).unwrap(), shipped);
    assert!(!page.text().contains("Written\""), "{}", page.text());
}

#[test]
fn a_dashboard_is_added_named_and_removed() {
    with_a_runtime_dir("metrics_adds_a_dashboard");
}

#[gpui::test]
fn metrics_adds_a_dashboard(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_adds_a_dashboard") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);

    // Execute
    page.press("add-dashboard");
    page.cx.simulate_input("My team");
    page.cx.simulate_keystrokes("enter");
    page.shows("This dashboard has no charts.");
    page.press("add-chart");
    page.save();
    let titles = metrics_charts("dashboards/my-team.json");
    page.press("remove-dashboard");
    page.hides("dashboard-my-team.json");

    // Assert
    assert_eq!(titles, ["New chart"]);
    assert!(!metrics_file("dashboards/my-team.json").exists());
}

#[test]
fn the_name_form_closes_with_cancel_escape_the_plus_and_another_dashboard() {
    with_a_runtime_dir("metrics_name_form");
}

#[gpui::test]
fn metrics_name_form(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_name_form") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);

    for close in ["dashboard-name-cancel", "add-dashboard", "dashboard-metrics/skills.json", ""] {
        // Execute
        page.press("add-dashboard");
        page.until("the form", |page| drawn(page.cx, "dashboard-name").is_some());
        page.cx.simulate_input("Never");
        if close.is_empty() {
            page.cx.simulate_keystrokes("escape");
        } else {
            page.press(close);
        }

        // Assert
        page.hides("dashboard-name-form");
    }
    assert!(!metrics_file("dashboards/never.json").exists());
}

#[test]
fn a_wrong_query_keeps_the_last_chart_and_cannot_be_saved() {
    with_a_runtime_dir("metrics_wrong_query");
}

#[gpui::test]
fn metrics_wrong_query(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_wrong_query") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    page.press("add-chart");
    page.until("the new chart", |page| page.nth("columns-chart-", 1).is_some());
    let chart = page.nth("columns-chart-", 1).unwrap();

    // Execute
    page.write("metrics-sql", "select nope from tokens");
    page.until("the error", |page| drawn(page.cx, "metrics-error").is_some());
    page.shows("no such column: nope");
    assert!(!page.text().contains("queryMetrics"));
    click(page.cx, "metrics-save");
    tick(page.cx);

    // Assert
    assert!(drawn(page.cx, &chart).is_some() && drawn(page.cx, "metrics-editor").is_some());
    assert!(!page.text().contains("in select nope") && !metrics_file(USAGE_COPY).exists());
}

#[test]
fn typing_sql_keeps_the_field_and_its_own_undo() {
    with_a_runtime_dir("metrics_types_sql");
}

#[gpui::test]
fn metrics_types_sql(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_types_sql") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    page.press("add-chart");
    page.write("metrics-sql", "select agent, sum(output) as output from tokens");
    page.until("no menus", |page| drawn(page.cx, "metrics-by").is_none() && drawn(page.cx, "metrics-use-menus").is_some());

    // Execute: the answer arrives while the field has the keyboard, and an undo then takes back the typing.
    page.press("metrics-type-bars");
    page.until("bars", |page| page.nth("bars-chart-", 2).is_some());
    page.press("metrics-sql");
    page.cx.simulate_keystrokes("end");
    page.cx.simulate_input(" group by 1");
    tick(page.cx);
    for _ in 0..80 {
        page.cx.simulate_keystrokes("secondary-z");
    }

    // Assert: the text is the one of the menus again, so the menus are back.
    page.until("the menus", |page| drawn(page.cx, "metrics-by").is_some());
}

#[test]
fn a_query_of_ones_own_is_saved_as_sql_and_drawn_as_a_table() {
    with_a_runtime_dir("metrics_saves_sql");
}

#[gpui::test]
fn metrics_saves_sql(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_saves_sql") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    page.press("add-chart");

    // Execute
    page.write("metrics-sql", "select agent, sum(output) as output from tokens");
    page.press("metrics-type-table");
    page.save();

    // Assert
    page.until("the table", |page| page.nth("table-chart-", 0).is_some());
    let text = std::fs::read_to_string(metrics_file(USAGE_COPY)).unwrap();
    let read: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(read["charts"][5]["query"], "select agent, sum(output) as output from tokens");
}

#[test]
fn a_failed_query_shows_its_reason_in_the_chart() {
    with_a_runtime_dir("metrics_fails");
}

#[gpui::test]
fn metrics_fails(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_fails") {
        return;
    }
    // Setup
    let mut daemon = FakeDaemon::default();
    daemon.answers().answer_metrics = Some(Box::new(|query| match query.sql.contains("model") {
        true => Err("The log is locked.\nTry again.".into()),
        false => answer_by_columns(query),
    }));
    daemon.start();

    // Execute
    let mut page = MetricsPage::open_with(cx, daemon);
    page.shows("The log is locked.");

    // Assert: the chart of the agents is drawn.
    page.until("the bars", |page| page.nth("bars-chart-", 0).is_some());
    assert!(!page.text().contains("Try again."));
}

#[test]
fn the_page_says_that_the_daemon_is_not_running() {
    with_a_runtime_dir("metrics_without_a_daemon");
}

#[gpui::test]
fn metrics_without_a_daemon(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_without_a_daemon") {
        return;
    }
    // Setup
    let daemon = FakeDaemon::default();
    daemon.answers().answer_metrics = Some(Box::new(answer_by_columns));

    // Execute
    let mut page = MetricsPage::open_with(cx, daemon);
    page.until("the reason", |page| page.nth("error-chart-", 0).is_some());
    page.daemon.start();

    // Assert
    page.until("the charts", |page| page.nth("bars-chart-", 0).is_some() && page.nth("error-chart-", 0).is_none());
}

#[test]
fn a_dashboard_file_saved_by_another_program_appears() {
    with_a_runtime_dir("metrics_outside_change");
}

#[gpui::test]
fn metrics_outside_change(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_outside_change") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    page.until("the folder", |_| metrics_file("dashboards").is_dir());

    // Execute
    std::fs::write(metrics_file("dashboards/theirs.json"), r#"{ "name": "Theirs", "charts": [] }"#).unwrap();

    // Assert
    page.until("the tab", |page| drawn(page.cx, "dashboard-theirs.json").is_some());
}

#[test]
fn a_mark_shows_its_values_with_the_pointer_and_with_the_keyboard() {
    with_a_runtime_dir("metrics_marks");
}

#[gpui::test]
fn metrics_marks(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_marks") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    page.until("the bars", |page| page.nth("bars-chart-", 1).is_some());
    let bars = page.nth("bars-chart-", 0).unwrap();
    let mark = drawn(page.cx, &bars).unwrap();

    // Execute and assert: with the pointer.
    let on_first_row = gpui::point(mark.left() + gpui::px(20.), mark.top() + gpui::px(10.));
    page.cx.simulate_mouse_move(on_first_row, None, gpui::Modifiers::default());
    page.until("the values", |page| drawn(page.cx, "metrics-tip").is_some());
    page.cx.simulate_mouse_move(gpui::point(gpui::px(5.), gpui::px(5.)), None, gpui::Modifiers::default());
    page.hides("metrics-tip");

    // Execute and assert: with the keyboard, which the page takes with a press.
    page.press("range-7");
    for _ in 0..80 {
        press_key(page.cx, "tab");
        tick(page.cx);
        if drawn(page.cx, "metrics-tip").is_some() {
            return;
        }
    }
    panic!("no mark took the keyboard in:\n{}", page.text());
}

#[test]
fn the_page_fits_the_window_when_it_is_wide_and_when_it_is_narrow() {
    with_a_runtime_dir("metrics_fits");
}

#[gpui::test]
fn metrics_fits(cx: &mut gpui::TestAppContext) {
    if !running_alone("metrics_fits") {
        return;
    }
    // Setup
    let mut page = MetricsPage::open(cx);
    page.press("add-chart");
    page.until("the editor", |page| drawn(page.cx, "metrics-editor").is_some());

    for (width, is_beside) in [(METRICS_WIDTH, true), (1000., false)] {
        // Execute
        page.resize(width);
        page.until("the layout", |page| {
            let [charts, editor] = ["metrics-charts", "metrics-editor"].map(|id| drawn(page.cx, id).unwrap());
            (editor.left() >= charts.right()) == is_beside
        });

        // Assert
        let [header, charts, editor] =
            ["metrics-header", "metrics-charts", "metrics-editor"].map(|id| drawn(page.cx, id).unwrap());
        assert!(editor.right() <= gpui::px(width + 1.) && editor.bottom() <= gpui::px(1001.), "{editor:?}");
        assert!(header.right() <= gpui::px(width + 1.) && charts.size.height > gpui::px(200.), "{header:?} {charts:?}");
        let chart = page.nth("edit-chart-", 0).unwrap();
        assert!(drawn(page.cx, &chart).unwrap().right() <= charts.right());
    }
}

// How much of each harness's allowance is used: a row for each in the sidebar, and
// the card it opens with every limit and what each role wrote this week.
import { div } from "gpui-kit";
import { h_flex, v_flex, ScrollHandle } from "gpui-base";
import { usage } from "egregore";
import { closeOverlay, openOverlay, props } from "herdr";

const OUTDATED = "Last reading: the daemon gives no new one";
const HARNESSES = { claude: "Claude Code", antigravity: "Antigravity", pi: "pi" };
const ROLES = {
  spec: "Spec", implementation: "Implementation", reviewer: "Adversarial review", aeon: "Aeon",
  "ci-repair": "CI repair", "conflict-repair": "Conflict repair", "comment-handover": "Comments",
  bespoke: "Bespoke", outside: "Non-egregore",
};
const LIMITS = {
  five_hour: { name: "5 hours", inWords: "5-hour limit" },
  week: { name: "Week", inWords: "weekly limit" },
  spend: { name: "Spend", inWords: "spending limit" },
};
const WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const NEAR = 20 * 60 * 60 * 1000;
const FAR = 6 * 24 * 60 * 60 * 1000;

const harnessName = id => HARNESSES[id] ?? id;
const roleName = ({ role, archon }) => archon ?? ROLES[role] ?? role;

// The limit closest to running out.
const nearest = limits => limits.reduce((most, limit) => !most || limit.used > most.used ? limit : most, null);

// When the whole harness runs again. The cooldown of one model leaves it others to run.
const cooldownEnd = harness => harness.cooldowns.find(cooldown => cooldown.model === null)?.until ?? null;

// The harnesses in use, without what has ended since the daemon last answered. `outdated`: the daemon did not
// give this reading on the last read.
function harnesses() {
  const now = Date.now();
  const read = usage();
  const outdated = !read.running || read.error !== null;
  return read.harnesses.map(harness => ({
    ...harness,
    outdated,
    limits: harness.limits.filter(limit => limit.resets_at === null || limit.resets_at > now),
    cooldowns: harness.cooldowns.filter(cooldown => cooldown.until > now),
  }));
}

// "14:05", "Thu 14:05" when it is more than 20 hours away, or "Jan 28" from 6 days away.
function clock(at) {
  const date = new Date(at);
  const time = [date.getHours(), date.getMinutes()].map(part => String(part).padStart(2, "0")).join(":");
  const away = at - Date.now();
  if (away >= FAR) return `${MONTHS[date.getMonth()]} ${date.getDate()}`;
  return away > NEAR ? `${WEEKDAYS[date.getDay()]} ${time}` : time;
}

function amount(tokens) {
  if (tokens >= 1e6) return `${(tokens / 1e6).toFixed(1)}M`;
  return tokens > 0 ? `${Math.round(tokens / 1e3)}k` : "0";
}

function tooltip(harness) {
  return harness.outdated ? `${inWords(harness)}. ${OUTDATED}` : inWords(harness);
}

function inWords(harness) {
  const name = harnessName(harness.id);
  const until = cooldownEnd(harness);
  if (until !== null) return `${name}, in cooldown until ${clock(until)}`;
  const limit = nearest(harness.limits);
  if (!limit) return name;
  const models = limit.group ? ` for ${limit.group}` : "";
  return `${name}, ${limit.used}% of the ${LIMITS[limit.window].inWords}${models} used`;
}

const meter = (t, limit, track, outdated) => div().h(8).bg(track)
  .child(div().h_full().w(`${Math.min(limit.used, 100)}%`).bg(outdated ? t.dim : t.foreground));

// What a row shows after its name, or null for a harness without a limit or a cooldown.
function reading(t, harness, folded, hovered) {
  const until = cooldownEnd(harness);
  if (until !== null) {
    // The folded sidebar has room for the time or the weekday, not both.
    const text = folded ? clock(until).replace(/ \d\d:\d\d$/, "") : `Until ${clock(until)}`;
    return [div().flex_none().text_size(folded ? 12 : 13).text_color(t.dim).child(text)];
  }
  const limit = nearest(harness.limits);
  if (!limit) return null;
  if (folded) return [div().flex_none().text_size(12).child(`${limit.used}%`)];
  return [
    meter(t, limit, hovered ? t.border : t.selected, harness.outdated).w(72).flex_none(),
    div().w(34).flex_none().text_right().text_size(13).child(`${limit.used}%`),
  ];
}

// Opens the card of the harness `id` under its row, or at the pointer when nobody pressed the row.
function openCard(id, bounds) {
  openOverlay({
    mod: "sheet-side", kind: "popup", width: 294, height: 0.7, props: { menu: "usage", harness: id },
    ...(bounds ? { at: { x: bounds.x, y: bounds.y + bounds.height + 4 } } : {}),
  });
}

// The harness rows of the sidebar. `row` draws an empty one.
export class UsageRows {
  constructor() {
    this.pressed = {};
    this.hovered = null;
  }

  list(t, folded, row) {
    return harnesses().flatMap(harness => {
      const { id } = harness;
      const shown = reading(t, harness, folded, this.hovered === id);
      if (folded && !shown) return [];
      const act = () => {
        openCard(id, this.pressed[id]);
        delete this.pressed[id];
      };
      const element = row(`usage-${id}`).tooltip(tooltip(harness))
        .on_hover((on, cx) => {
          if (on) this.hovered = id;
          else if (this.hovered === id) this.hovered = null;
          cx.notify();
        })
        .on_mouse_down("left", e => { this.pressed[id] = e.bounds; })
        .on_click(act)
        .when(harness.outdated, el => el.text_color(t.dim))
        .when(!folded, el => el.child(div().flex_1().min_w(0).truncate().child(harnessName(id))))
        .children(shown ?? []);
      return [{ key: `usage:${id}`, element, act }];
    });
  }
}

function limitLines(t, limit, outdated) {
  const { name } = LIMITS[limit.window];
  return v_flex().py(3)
    .child(h_flex().gap(10).items_center()
      .child(div().w(62).flex_none().child(name))
      .child(meter(t, limit, t.selected, outdated).flex_1())
      .child(div().w(40).flex_none().text_right().font_medium().child(`${limit.used}%`)))
    .when(limit.resets_at !== null, el => el.child(div().pl(72).text_size(13).text_color(t.dim)
      .child(`Resets ${clock(limit.resets_at)}`)));
}

// The limits, with the name of each group of models over its own.
function limitList(t, { limits, outdated }) {
  return limits.flatMap((limit, i) => {
    if (!limit.group || limit.group === limits[i - 1]?.group) return [limitLines(t, limit, outdated)];
    return [div().pt(i === 0 ? 0 : 8).text_size(13).text_color(t.dim).child(limit.group), limitLines(t, limit, outdated)];
  });
}

function cooldownList(t, cooldowns) {
  return cooldowns.map(({ model, until }) => div().py(3).text_size(13).text_color(t.dim)
    .child(`${model ? `${model}, in` : "In"} cooldown until ${clock(until)}`));
}

function tokenTable(t, tokens) {
  const line = (left, right) => h_flex().gap(10).justify_between()
    .child(div().flex_1().min_w(0).truncate().child(left)).child(div().flex_none().child(right));
  return v_flex().mt(10).border_t(1).border_color(t.border)
    .child(line("Last 7 days", "Tokens written").pt(8).pb(2).text_size(13).text_color(t.dim))
    .children(tokens.map(entry => line(roleName(entry), amount(entry.output)).py(3)));
}

export class UsageCard {
  constructor(id, cx) {
    this.id = id;
    this.scroll = ScrollHandle.new();
    this.focus = cx.focus_handle();
    this.focus.focus();
  }

  render(t) {
    const harness = harnesses().find(harness => harness.id === this.id)
      ?? { outdated: false, limits: [], cooldowns: [], tokens: [] };
    return v_flex().id("usage-card").track_focus(this.focus).w_full().min_h(0).px(14).py(12).bg(t.popover)
      .text_size(15).line_height(1.4).text_color(t.foreground)
      .overflow_y_scrollbar().mode("hover").track_scroll(this.scroll)
      .on_key_down((e, cx) => {
        if (e.key !== "escape") return;
        closeOverlay(props().overlay);
        cx.stop_propagation();
      })
      .child(div().pb(8).text_size(16).font_bold().child(harnessName(this.id)))
      .when(harness.outdated, el => el.child(div().pb(8).text_size(13).text_color(t.dim).child(OUTDATED)))
      .children(cooldownList(t, harness.cooldowns))
      .children(limitList(t, harness))
      .when(harness.tokens.length > 0, el => el.child(tokenTable(t, harness.tokens)));
  }
}

// The cards each pane shows: a decision, an approval request, a spec review, and a line of decision history.

import { div } from "gpui-kit";
import { v_flex, h_flex, Textarea, Input } from "gpui-base";
import { ago, button, caption, clock, dot, inner, link, row, ruler, section, slab, when } from "./look.js";

const SHOWN_ELSEWHERE = new Set(["Question", "Issue"]);

export function decisionCard(d, place, l, act) {
  const { face, frame } = slab(`decision-${d.id}`, l, place.behind);
  return frame(face
    .child(meta(d, l, act, `asked ${ago(d.asked_at)}${place.count > 1 ? ` · ${place.index} of ${place.count}` : ""}`))
    .when(Boolean(d.issue_title), (el) => el.child(issueTitle(d, l)))
    .child(title(d.question, l))
    .children(d.parts.filter((p) => !SHOWN_ELSEWHERE.has(p.label)).map((p) => part(p, d, l)))
    .child(links(d, l, act))
    .child(Textarea.new(act.draft))
    .child(h_flex().justify_end().child(button(`answer-${d.id}`, "Answer", l, (cx) => act.submit(cx), { primary: true, busy: act.busy }))));
}

// Leads with why each file should change, since that is what the maintainer judges; the paths sit under the reasons.
export function approvalCard(d, l, act) {
  const { face, frame } = slab(`approval-${d.id}`, l);
  return frame(face
    .child(meta(d, l, act, `asked ${ago(d.asked_at)}`))
    .when(Boolean(d.issue_title), (el) => el.child(issueTitle(d, l)))
    .child(caption(`${d.terminal} wants to change`, l))
    .children(d.files.map((f) => v_flex().gap(3)
      .child(title(f.reason, l))
      .child(h_flex().gap(8).items_center().child(dot(l, true)).child(div().text_size(l.size - 1).text_color(l.t.muted).child(f.path)))))
    .when(Boolean(d.background), (el) => el.child(section("Background", div().child(d.background), l)))
    .child(links(d, l, act))
    .child(h_flex().gap(8).items_center()
      .child(div().flex_1().child(Input.new(act.draft)))
      .child(button(`refuse-${d.id}`, "Refuse", l, (cx) => act.submit(cx, false), { busy: act.busy }))
      .child(button(`approve-${d.id}`, "Approve", l, (cx) => act.submit(cx, true), { primary: true, busy: act.busy }))));
}

export function specCard(s, l, act) {
  const total = Math.max(1, (Date.parse(s.closes_at) - Date.parse(s.requested_at)) / 1000);
  const left = Math.max(0, (Date.parse(s.closes_at) - Date.now()) / 1000);
  const { face, frame } = slab(`spec-${s.repo}-${s.issue}-${s.episode}`, l);
  return frame(face.gap(8)
    .child(h_flex().justify_between().items_center()
      .child(issue(s, l, act))
      .child(h_flex().gap(4).child(div().text_color(l.t.accent).child(countdown(left))).child(div().child("left"))))
    .child(ruler(Math.round(total / 60), 1 - left / total, l))
    .child(h_flex().justify_between().items_center().text_size(l.size - 1).text_color(l.t.muted)
      .child(div().child(`asked ${clock(s.requested_at)}`))
      .when(Boolean(s.spec_file), (el) => el.child(link(`spec-file-${s.repo}-${s.issue}`, "Spec file", l, (cx) => act.open(fileUrl(s.spec_file), cx))))
      .when(Boolean(s.agent), (el) => el.child(link(`spec-agent-${s.agent}`, `Agent ${s.agent}`, l, () => act.focus(s.agent))))
      .child(div().child(`hand-over ${clock(s.closes_at)}`))));
}

export function historyEntry(d, newest, l, act) {
  return v_flex().id(`history-${d.id}`).relative().gap(3).pl(16).pb(14)
    .child(div().absolute().left(-4).top(5).child(dot(l, newest).when(!newest, (el) => el.bg(l.t.background))))
    .child(h_flex().justify_between().text_size(l.size - 1).text_color(l.t.muted)
      .child(h_flex().gap(4).child(div().child(`#${d.id} ·`)).child(issue(d, l, act)))
      .child(div().child(when(d.answer.answered_at))))
    .child(div().child(d.question))
    .child(div().text_color(l.t.muted).child(`→ ${d.answer.text}`));
}

export function history(entries) {
  return v_flex().ml(4).border_l_1().children(entries);
}

function meta(d, l, act, right) {
  return h_flex().justify_between().items_center().text_size(l.size - 1).text_color(l.t.muted)
    .child(h_flex().gap(4).child(div().child(`#${d.id} ·`)).child(issue(d, l, act)))
    .child(div().child(right));
}

function issueTitle(d, l) {
  return div().mt(-6).text_size(l.size - 1).text_color(l.t.muted).child(d.issue_title);
}

function issue(item, l, act) {
  const name = `${item.repo} ${item.issue}`;
  return item.issue_url ? link(`issue-${name}`, name, l, (cx) => act.open(item.issue_url, cx)) : div().child(name);
}

function title(text, l) {
  return div().text_size(l.size + 2).font_semibold().child(text);
}

function part(p, d, l) {
  if (!p.items) return section(p.label, div().child(p.text), l);
  const chosen = recommendedOption(d);
  return section(p.label, v_flex().children(p.items.map((item, i) => h_flex().gap(8).items_center()
    .child(dot(l, i === chosen))
    .child(div().text_color(i === chosen ? l.t.foreground : l.t.muted).child(`${i + 1}. ${item}`)))), l);
}

// Finds the option the recommendation names, by its number or its words, so the accent marks it; none when unsure.
function recommendedOption(d) {
  const text = d.recommendation.trim();
  const byNumber = /^(\d+)\b/.exec(text);
  if (byNumber && Number(byNumber[1]) <= d.options.length) return Number(byNumber[1]) - 1;
  return d.options.findIndex((option) => text.toLowerCase().startsWith(option.toLowerCase()));
}

function links(d, l, act) {
  return row().border_t_1().border_color(inner(l)).pt(9)
    .when(Boolean(d.issue_url), (el) => el.child(link(`issue-link-${d.id}`, "Issue", l, (cx) => act.open(d.issue_url, cx))))
    .when(Boolean(d.pull_request_url), (el) => el.child(link(`pr-link-${d.id}`, `Pull request #${d.pull_request_url?.split("/").pop()}`, l, (cx) => act.open(d.pull_request_url, cx))))
    .child(link(`agent-link-${d.id}`, `Agent ${d.terminal}`, l, () => act.focus(d.terminal)));
}

// Turns a local path into the file:// URL the pane's open action takes.
function fileUrl(path) {
  return `file://${path.split("/").map(encodeURIComponent).join("/")}`;
}

function countdown(seconds) {
  const s = Math.floor(seconds);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}


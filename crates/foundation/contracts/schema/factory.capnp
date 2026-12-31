@0xb4f81d2c9a67e301;

enum GraphProgress {
  notStarted @0;
  started @1;
  finished @2;
}

enum GraphHoldKind {
  finished @0;
  free @1;
  waitsOn @2;
  heldOutside @3;
  inCycle @4;
}

struct GraphNode {
  key @0 :Text;
  label @1 :Text;
  title @2 :Text;
  status @3 :Text;
  progress @4 :GraphProgress;
  outside @5 :Bool;
  column @6 :UInt32;
  row @7 :UInt32;
  loose @8 :Bool;
  holdKind @9 :GraphHoldKind;
  holdKeys @10 :List(Text);
  holdsUp @11 :List(Text);
  hasUrl @12 :Bool;
  url @13 :Text;
}

struct GraphEdge {
  fromIndex @0 :UInt32;
  toIndex @1 :UInt32;
  cycle @2 :Bool;
}

struct GraphSnapshot {
  project @0 :Text;
  nodes @1 :List(GraphNode);
  edges @2 :List(GraphEdge);
  finishedNote @3 :Text;
}

interface GraphViewer {
  listProjects @0 () -> (projects :List(Text));
  snapshot @1 (project :Text) -> (snapshot :GraphSnapshot, found :Bool);
  allSnapshots @2 () -> (snapshots :List(GraphSnapshot));
}

enum IssueActionKind {
  start @0;
  pause @1;
  resume @2;
  hold @3;
  release @4;
  addToQueue @5;
  removeFromQueue @6;
  bringBack @7;
}

enum WorkStep {
  queued @0;
  spec @1;
  specReview @2;
  implementation @3;
  pullRequest @4;
  merged @5;
}

enum WorkWaiter {
  operator @0;
  aeon @1;
  agent @2;
  egregore @3;
}

struct WorkCondition {
  name @0 :Text;
  reason @1 :Text;
  waitsOn @2 :WorkWaiter;
  hasUntil @3 :Bool;
  until @4 :UInt64;
}

struct WorkIssue {
  id @0 :Text;
  project @1 :Text;
  issue @2 :Text;
  hasTitle @3 :Bool;
  title @4 :Text;
  hasPriority @5 :Bool;
  priority @6 :Text;
  step @7 :WorkStep;
  conditions @8 :List(WorkCondition);
  hasUrl @9 :Bool;
  url @10 :Text;
  uniqueKey @11 :Bool; # whether no pull request of the project can have the key `issue`
  labels @12 :List(Text);
  actions @13 :List(IssueActionKind); # what the operator can do to the issue now
}

struct WorkPullRequest {
  number @0 :UInt64;
  url @1 :Text;
}

struct WorkAgent {
  name @0 :Text;
  terminal @1 :Text;
  hasStage @2 :Bool;
  stage @3 :Text;
  harness @4 :Text;
  hasModel @5 :Bool;
  model @6 :Text;
}

struct WorkSpec {
  revision @0 :UInt32;
  author @1 :Text;
  text @2 :Text;
  createdAt @3 :UInt64;
  hasRuling @4 :Bool;
  ruling @5 :WorkRuling;
}

struct WorkRuling {
  # "approved" or "denied".
  verdict @0 :Text;
  by @1 :Text;
  reason @2 :Text;
  at @3 :UInt64;
}

struct WorkAnswer {
  by @0 :Text;
  text @1 :Text;
  at @2 :UInt64;
}

struct WorkQuestion {
  id @0 :Text;
  agent @1 :Text;
  question @2 :Text;
  why @3 :Text;
  hasThread @4 :Bool;
  thread @5 :Text;
  askedAt @6 :UInt64;
  hasAnswer @7 :Bool;
  answer @8 :WorkAnswer;
}

struct WorkChange {
  id @0 :UInt64;
  at @1 :UInt64;
  subject @2 :Text;
  field @3 :Text;
  hasOld @4 :Bool;
  old @5 :Text;
  hasNew @6 :Bool;
  new @7 :Text;
  hasReason @8 :Bool;
  reason @9 :Text;
}

struct WorkStepChange {
  step @0 :WorkStep;
  at @1 :UInt64;
  hasWaitedOn @2 :Bool;
  waitedOn @3 :WorkWaiter;
}

struct WorkItem {
  issue @0 :WorkIssue;
  hasPullRequest @1 :Bool;
  pullRequest @2 :WorkPullRequest;
  agents @3 :List(WorkAgent);
  hasSpec @4 :Bool;
  spec @5 :WorkSpec;
  questions @6 :List(WorkQuestion);
  history @7 :List(WorkChange);
  steps @8 :List(WorkStepChange);
}

struct MergedPullRequest {
  project @0 :Text;
  number @1 :UInt64;
  title @2 :Text;
  url @3 :Text;
  mergedAt @4 :UInt64;
}

enum PullRequestHold {
  reviewTriage @0;
  awaitsReapproval @1;
  operator @2;
}

struct LinesChanged {
  added @0 :UInt64;
  removed @1 :UInt64;
}

struct HeldPullRequest {
  hold @0 :PullRequestHold;
  hasSize @1 :Bool;
  size @2 :LinesChanged;
}

enum WorkReactionKind {
  pin @0;
  dismiss @1;
}

struct WorkReactionUndo {
  id @0 :UInt64;
  kind @1 :WorkReactionKind;
  undoUntilMs @2 :UInt64;
  undoMs @3 :UInt64;
}

struct WorkForOperator {
  id @0 :Text;
  project @1 :Text;
  key @2 :Text;
  title @3 :Text;
  hasUrl @4 :Bool;
  url @5 :Text;
  ask :union {
    heldPullRequest @6 :HeldPullRequest;
    underSpecifiedIssue @7 :Void;
  }
  reasons @8 :List(Text);
  revision @9 :Text;
  pinned @10 :Bool;
  dismissed @11 :Bool;
  hasUndo @12 :Bool;
  undo @13 :WorkReactionUndo;
  hasIssue @14 :Bool;
  issue @15 :Text; # what `IssueControl` takes for the issue, or for the issue of the pull request
}

enum MentionKind {
  aeon @0;
  agent @1;
  archon @2;
}

# A name the operator can type after `@` in a reply.
struct MentionName {
  name @0 :Text;
  kind @1 :MentionKind;
  about @2 :Text;
  hasProject @3 :Bool;
  project @4 :Text;
}

# The issues in the queue and in progress, as the daemon last read them, what it saw merge, the newest first, and what
# waits for the operator. `work`, `item`, and `forOperator` fail until it has read its projects.
interface WorkViewer {
  work @0 () -> (issues :List(WorkIssue));
  item @1 (id :Text) -> (item :WorkItem, found :Bool);
  merged @2 (limit :UInt32) -> (pullRequests :List(MergedPullRequest));
  mentionNames @3 () -> (names :List(MentionName));
  # Held pull requests, then under-specified issues, with the dismissed ones.
  forOperator @4 () -> (work :List(WorkForOperator));
}

# Runs the issue commands of one servitor. `issue` is the identifier as the servitor typed it, and each result carries
# it as the tracker writes it.
interface IssueDesk {
  submitSpec @0 (repo :Text, issue :Text, spec :Text) -> (issue :Text);
  blockSpec @1 (repo :Text, issue :Text, reason :Text) -> (issue :Text);
  resolveIssue @2 (repo :Text, issue :Text, comment :Text) -> (issue :Text);
  # Whether this servitor is asked to stop, so its stop hook lets its turn end with work unfinished.
  stopAsked @3 () -> (asked :Bool);
  # Asks for a review of the change at the commit that the servitor's worktree is on. `told` is what the servitor does next,
  # here and below.
  requestReview @4 (repo :Text, issue :Text) -> (told :Text);
  # Stores the report of a reviewer. Without `hasReport`, the reviewer found nothing.
  submitReview @5 (repo :Text, issue :Text, hasReport :Bool, report :Text) -> (told :Text);
  # Stores what the servitor decided about `finding`, such as `1.2`. With `hasReason`, it declined the finding.
  answerFinding @6 (repo :Text, issue :Text, finding :Text, hasReason :Bool, reason :Text) -> (told :Text);
  # What the reviews of the servitor's change still need before its pull request in `repo` can open, and the section that
  # the pull request gets. Each is empty when there is nothing to say.
  reviewState @7 (repo :Text) -> (missing :Text, section :Text);
}

enum LimitWindow {
  fiveHour @0;
  week @1;
  spend @2;
}

struct AllowanceLimit {
  window @0 :LimitWindow;
  hasGroup @1 :Bool;
  group @2 :Text;
  usedPercent @3 :UInt32;
  hasResetsAt @4 :Bool;
  resetsAt @5 :UInt64;
}

struct HarnessCooldown {
  hasModel @0 :Bool;
  model @1 :Text;
  until @2 :UInt64;
}

struct RoleTokens {
  role @0 :Text;
  hasArchon @1 :Bool;
  archon @2 :Text;
  output @3 :UInt64;
}

struct HarnessUsage {
  id @0 :Text;
  limits @1 :List(AllowanceLimit);
  cooldowns @2 :List(HarnessCooldown);
  tokens @3 :List(RoleTokens);
}

# How much of each harness's allowance is used, from what the daemon last read.
interface UsageViewer {
  usage @0 () -> (harnesses :List(HarnessUsage));
}

# Takes the limits and the cost that the Claude Code session of one agent shows.
interface UsageDesk {
  # `costMicrousd` is the cost since the process of the session started, in millionths of a US dollar.
  report @0 (limits :List(AllowanceLimit), costMicrousd :UInt64) -> ();
}

# Takes the sessions that one agent runs, so that the daemon can read when each last got an entry.
interface TranscriptDesk {
  # `transcript` is the absolute path of the session's transcript, which may not exist yet. `rootSessionId` is the session
  # that started this one as a subagent, or empty when the agent runs it directly.
  report @0 (harness :Text, sessionId :Text, transcript :Text, rootSessionId :Text) -> ();
}

# Makes the worktrees of one archon. Its socket names the archon, so no call does.
interface WorktreeDesk {
  # Makes a worktree of `repo` on the new branch `branch`. The archon can write to it from its next turn on.
  create @0 (repo :Text, branch :Text) -> (path :Text);
  # The open pull requests of the archon's branches, each as `owner/repo#number`, as the forges list them now. Refuses a
  # `branch` of `repo` that the archon has no worktree of. `place` is the table or file that sets `limit`.
  openPullRequests @1 (repo :Text, branch :Text) -> (archon :Text, limit :UInt32, open :List(Text), place :Text);
}

enum SnagKind {
  repair @0;
  improvement @1;
}

struct SnagReport {
  kind @0 :SnagKind;
  summary @1 :Text;
  model @2 :Text;
  hasHypothesis @3 :Bool;
  hypothesis @4 :Text;
  hasProject @5 :Bool;
  project @6 :Text;
  # The repository of the directory that the agent ran the command in. The daemon uses it only for the aeon and archons.
  here @7 :Text;
  fileIssue @8 :Bool;
}

# Records and files the snags of one agent. `recorded` is false when no project was named and the machine config does not
# list `here`. Nothing has changed then. `hasIssue` is true when the snag has an issue, whichever report filed it.
interface SnagDesk {
  report @0 (report :SnagReport) -> (recorded :Bool, told :Text, hasIssue :Bool);
}

# One value of an answer to a metrics query.
struct MetricsValue {
  union {
    null @0 :Void;
    integer @1 :Int64;
    real @2 :Float64;
    text @3 :Text;
  }
}

struct MetricsRow {
  values @0 :List(MetricsValue);
}

struct MetricsAnswer {
  columns @0 :List(Text);
  rows @1 :List(MetricsRow);
  # Whether the row limit or the size limit left rows out.
  cutShort @2 :Bool;
}

struct MetricsQuery {
  sql @0 :Text;
  hasSince @1 :Bool;
  # A calendar day, as `YYYY-MM-DD`.
  since @2 :Text;
  hasProject @3 :Bool;
  project @4 :Text;
}

# Runs one read-only `select` over the published tables.
interface MetricsViewer {
  query @0 (query :MetricsQuery) -> (answer :MetricsAnswer);
}

enum IssueChangeState {
  waiting @0; # applies when its undo time ends
  applied @1;
  notApplied @2; # the daemon stopped before its undo time ended
}

struct RecentIssueChange {
  id @0 :UInt64;
  work @1 :Text;
  project @2 :Text;
  issue @3 :Text;
  action @4 :IssueActionKind;
  undoUntilMs @5 :UInt64;
  undoMs @6 :UInt64;
  state @7 :IssueChangeState;
}

struct IssueOutsideQueue {
  id @0 :Text;
  project @1 :Text;
  issue @2 :Text;
  title @3 :Text;
  isRemoved @4 :Bool;
}

# What the operator does to single issues. Every `id` is that of a `WorkIssue` or an `IssueOutsideQueue`. `start` and
# `resume` apply when their undo time ends, and the others apply before they return. Each returns the change that `undo`
# takes, or fails and says why the daemon does not take the action now.
interface IssueControl {
  start @0 (id :Text, skipTriage :Bool, skipSlots :Bool) -> (change :UInt64);
  pause @1 (id :Text) -> (change :UInt64);
  resume @2 (id :Text) -> (change :UInt64);
  hold @3 (id :Text) -> (change :UInt64);
  release @4 (id :Text) -> (change :UInt64);
  addToQueue @5 (id :Text) -> (change :UInt64);
  removeFromQueue @6 (id :Text) -> (change :UInt64);
  # Takes back the removal of every issue of `project`.
  bringBackRemoved @7 (project :Text) -> (changes :List(UInt64));
  undo @8 (change :UInt64) -> ();
  # Makes a change that was not applied wait for a new undo time.
  sendAgain @9 (change :UInt64) -> ();
  # The changes that can still be undone, and those not applied.
  changes @10 () -> (changes :List(RecentIssueChange));
  # At most 40 open issues whose key and title contain every word of `query`, those the operator removed first.
  outsideQueue @11 (query :Text) -> (issues :List(IssueOutsideQueue));
}

enum PullRequestAction {
  approve @0;
  sendBack @1;
}

enum PullRequestChangeState {
  waiting @0; # applies when its undo time ends
  applying @1; # the daemon posts the review, so it can no longer be undone
  applied @2;
  notApplied @3; # nothing was approved or sent back, and `reason` says why
}

struct RecentPullRequestChange {
  id @0 :UInt64;
  work @1 :Text;
  project @2 :Text;
  pullRequest @3 :Text;
  hasIssue @4 :Bool;
  issue @5 :Text;
  action @6 :PullRequestAction;
  undoUntilMs @7 :UInt64;
  undoMs @8 :UInt64;
  state @9 :PullRequestChangeState;
  reason @10 :Text;
}

# What the operator does to a held pull request. `work` is the id of a held `WorkForOperator`, and `revision` its
# revision, which is the head the caller showed. Each action applies when its undo time ends. It returns the change that
# `undo` takes, or fails and says why the daemon does not take the action now.
interface PullRequestControl {
  approve @0 (work :Text, revision :Text) -> (change :UInt64);
  sendBack @1 (work :Text, revision :Text) -> (change :UInt64);
  undo @2 (change :UInt64) -> ();
  # Makes a change that was not applied wait for a new undo time.
  sendAgain @3 (change :UInt64) -> ();
  # The changes that wait or that the daemon applies now, and those not applied.
  changes @4 () -> (changes :List(RecentPullRequestChange));
}

# What the open issues of a project offer its pickup filter. `open` is how many there are.
struct PickupChoices {
  open @0 :UInt32;
  labels @1 :List(Text);
  creators @2 :List(Text);
  statuses @3 :List(Text);
}

# Asks the tracker of a project about its open issues. Changes nothing.
interface PickupViewer {
  choices @0 (project :Text) -> (choices :PickupChoices);
  # How many open issues pass `pickup`, a `[pickup]` table as JSON, which the manifest need not hold.
  countPassing @1 (project :Text, pickup :Text) -> (issues :UInt32);
}

interface FactoryService {
  graphViewer @0 () -> (viewer :GraphViewer);
  workViewer @1 () -> (viewer :WorkViewer);
  usageViewer @2 () -> (viewer :UsageViewer);
  metricsViewer @3 () -> (viewer :MetricsViewer);
  pickupViewer @4 () -> (viewer :PickupViewer);
  issueControl @5 () -> (control :IssueControl);
  pullRequestControl @6 () -> (control :PullRequestControl);
}

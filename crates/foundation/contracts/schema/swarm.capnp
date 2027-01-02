@0xc7a3b49d8e21f052;

using Common = import "common.capnp";

enum PollingState {
  polling @0;
  paused @1;
  stopped @2;
}

enum LogTone {
  plain @0;
  quiet @1;
  warning @2;
}

enum LogBlock {
  none @0;
  passStart @1;
  passEnd @2;
}

struct KeyValue {
  key @0 :Text;
  value @1 :Text;
}

struct LogRecord {
  seq @0 :Common.Seq;
  timestamp @1 :Text;
  verb @2 :Text;
  text @3 :Text;
  sentences @4 :List(Text);
  tone @5 :LogTone;
  block @6 :LogBlock;
  hasNextPass @7 :Bool;
  nextPass @8 :Text;
}

struct TerminalSnapshot {
  address @0 :Text;
  name @1 :Text;
  hasName @2 :Bool;
  cwd @3 :Text;
  statusState @4 :Text;
  labels @5 :List(KeyValue);
  startedAt @6 :UInt64;
  hasStartedAt @7 :Bool;
  statusSince @8 :UInt64;
  hasStatusSince @9 :Bool;
  statusMessage @10 :Text;
  hasStatusMessage @11 :Bool;
  foreground @12 :Text;
  hasForeground @13 :Bool;
  hasUsageLimit @14 :Bool;
  usageLimitText @15 :Text;
  usageLimitResetsAt @16 :UInt64;
  hasUsageLimitResetsAt @17 :Bool;
}

# Time in which memory pressure held an agent back, in Unix epoch seconds.
struct PressureSpanRecord {
  from @0 :UInt64;
  until @1 :UInt64;
}

struct ActivityMarkRecord {
  terminal @0 :Text;
  state @1 :Text;
  hasStatusMessage @2 :Bool;
  statusMessage @3 :Text;
  hasForeground @4 :Bool;
  foreground @5 :Text;
  since @6 :UInt64;
  pressure @7 :List(PressureSpanRecord);
}

struct HeldMessageRecord {
  terminal @0 :Text;
  about @1 :Text;
  reason @2 :Text;
  heldAt @3 :UInt64;
}

struct AgentCounts {
  working @0 :UInt32;
  waiting @1 :UInt32;
  aeon @2 :Text;
  stopping @3 :UInt32;
  stopped @4 :UInt32;
}

struct Cooldown {
  harness @0 :Text;
  # Absent when the whole harness cools down.
  hasModel @1 :Bool;
  model @2 :Text;
  until @3 :UInt64;
}

struct SwarmSnapshot {
  polling @0 :PollingState;
  agents @1 :AgentCounts;
  terminals @2 :List(TerminalSnapshot);
  nowEpochSecs @3 :UInt64;
  cooldowns @4 :List(Cooldown);
  # When an agent can next start. Absent while one can start now.
  hasNoAgentsUntil @5 :Bool;
  noAgentsUntil @6 :UInt64;
  # When the live aeon's usage limit ends. Absent while it is at none.
  hasAeonLimitUntil @7 :Bool;
  aeonLimitUntil @8 :UInt64;
  # Since when agents are at their shared memory limit. Absent while they are below it.
  hasMemoryLimitSince @9 :Bool;
  memoryLimitSince @10 :UInt64;
}

interface LogSink {
  onRecord @0 (record :LogRecord) -> (ack :Common.StreamAck);
}

interface LogStream {
  recent @0 (afterSeq :Common.Cursor, limit :UInt32) -> (records :List(LogRecord));
  subscribe @1 (afterSeq :Common.Cursor, sink :LogSink) -> ();
}

interface SwarmObserver {
  snapshot @0 () -> (snapshot :SwarmSnapshot);
  agentActivity @1 () -> (marks :List(ActivityMarkRecord));
  heldMessages @2 (repo :Text) -> (messages :List(HeldMessageRecord));
  isHarnessInCooldown @3 (harness :Text, nowEpochSecs :UInt64) -> (cooling :Bool);
  isModelInCooldown @4 (harness :Text, model :Text, nowEpochSecs :UInt64) -> (cooling :Bool);
}

# The newest change of the polling state that can still be undone. A change to `polling` waits until `undoUntilMs`. Any
# other change is already in force.
struct PollingUndo {
  id @0 :UInt64;
  from @1 :PollingState;
  to @2 :PollingState;
  # Milliseconds since the epoch.
  undoUntilMs @3 :UInt64;
  # The full undo time.
  undoMs @4 :UInt64;
}

interface DaemonControl {
  pollingState @0 () -> (state :PollingState);
  setPollingState @1 (state :PollingState, updatedAt :UInt64) -> ();
  requestShutdown @2 () -> ();
  # Tells one agent that was asked to stop to continue. `agent` is its terminal address or its name.
  resumeAgent @3 (agent :Text) -> ();
  # Pauses or stops at once, and polls when the undo time ends. `changed` is false, and `id` is unset, when `state` is
  # already in force, which drops a Play that waits, or when a Play already waits for `polling`.
  changePolling @4 (state :PollingState) -> (changed :Bool, id :UInt64);
  undoPolling @5 (id :UInt64) -> ();
  # The state in force, with the change that can be undone, read together.
  pollingUndo @6 () -> (state :PollingState, found :Bool, undo :PollingUndo);
  # Ends the cooldowns of `harness` and of every model on it. `ended` is false when none was running.
  endCooldown @7 (harness :Text) -> (ended :Bool);
}

interface SwarmControl {
  send @0 (terminal :Text, text :Text) -> ();
  killAndRemove @1 (terminal :Text) -> ();
}

enum MailboxPriority {
  waking @0;
  passive @1;
}

enum EnqueueOutcome {
  queued @0;
  deduplicated @1;
  unknownAgent @2;
}

enum ItemClosure {
  answered @0;
  dismissed @1;
}

struct MailboxItemRequest {
  agentName @0 :Text;
  source @1 :Text;
  dedupeKey @2 :Text;
  priority @3 :MailboxPriority;
  peerId @4 :Text;
  peerRole @5 :Text;
  threadId @6 :Text;
  replyChannel @7 :Text;
  title @8 :Text;
  body @9 :Text;
  payloadJson @10 :Text;
  arrivedAt @11 :UInt64;
}

struct ArchonSummary {
  name @0 :Text;
  lifecycle @1 :Text;
  state @2 :Text;
  queuedWaking @3 :UInt32;
  queuedPassive @4 :UInt32;
  hasNextWakeAt @5 :Bool;
  nextWakeAt @6 :UInt64;
  lastContextTokens @7 :UInt64;
  wakesToday @8 :UInt32;
  refusedWakesToday @9 :UInt32;
  lastBatchOutcome @10 :Text;
}

# A pending mailbox item.
struct ArchonMail {
  id @0 :Text;
  title @1 :Text;
  body @2 :Text;
  # Both are empty when the item has no sender, such as an event.
  fromRole @3 :Text;
  fromId @4 :Text;
  source @5 :Text;
  # Seconds since the epoch.
  arrivedAt @6 :UInt64;
}

struct ArchonWake {
  # Seconds since the epoch.
  firedAt @0 :UInt64;
  trigger @1 :Text;
  outcome @2 :Text;
  # Input, cached input, and output.
  tokens @3 :UInt64;
}

struct ArchonActivity {
  name @0 :Text;
  state @1 :Text;
  hasNextWakeAt @2 :Bool;
  # Seconds since the epoch.
  nextWakeAt @3 :UInt64;
  # Both lists have the newest first.
  mail @4 :List(ArchonMail);
  wakes @5 :List(ArchonWake);
}

enum ArchonChangeKind {
  wake @0;
  message @1;
  dismiss @2;
}

# A change of the operator that can still be undone.
struct ArchonChange {
  id @0 :UInt64;
  kind @1 :ArchonChangeKind;
  agent @2 :Text;
  # Milliseconds since the epoch.
  undoUntilMs @3 :UInt64;
  # The full undo time.
  undoMs @4 :UInt64;
}

struct ArchonAlarmRecord {
  id @0 :Text;
  agentName @1 :Text;
  fireAt @2 :UInt64;
  reason @3 :Text;
  createdBy @4 :Text;
  status @5 :Text;
  createdAt @6 :UInt64;
}

interface MailboxIngress {
  enqueue @0 (item :MailboxItemRequest) -> (outcome :EnqueueOutcome, itemId :Text);
  closeItem @1 (agent :Text, itemId :Text, closure :ItemClosure, reason :Text) -> ();
}

interface ArchonControl {
  listArchons @0 () -> (archons :List(ArchonSummary));
  setBriefing @1 (agent :Text, key :Text, body :Text, hasExpiresAt :Bool, expiresAt :UInt64) -> ();
  clearBriefing @2 (agent :Text, key :Text) -> ();
  setMute @3 (agent :Text, peerId :Text, muted :Bool, reason :Text) -> ();
  triggerWake @4 (agent :Text, reason :Text) -> ();
  # Returns the address of the archon's Herdr terminal. Without one, the daemon starts it and resumes the last session.
  openTerminal @5 (agent :Text) -> (address :Text);
  scheduleAlarm @6 (agent :Text, fireAt :UInt64, reason :Text) -> (alarm :ArchonAlarmRecord);
  cancelAlarm @7 (agent :Text, alarmId :Text) -> (cancelled :Bool);
  listAlarms @8 (agent :Text) -> (alarms :List(ArchonAlarmRecord));
  # Only the operator can call the methods below. No grant of an agent allows them.
  archonActivity @9 () -> (archons :List(ArchonActivity), changes :List(ArchonChange));
  # Wakes `agent` when the undo time ends. `changed` is false, and `id` is unset, while such a wake already waits.
  wakeArchon @10 (agent :Text) -> (changed :Bool, id :UInt64);
  # Queues `text` for `agent`, which gets it when the undo time ends.
  messageArchon @11 (agent :Text, text :Text) -> (id :UInt64);
  # Dismisses an item at once. It fails when the item is not pending, such as while a turn reads it.
  dismissMail @12 (agent :Text, itemId :Text) -> (id :UInt64);
  undoArchonChange @13 (id :UInt64) -> ();
}

interface SwarmService {
  observer @0 () -> (observer :SwarmObserver);
  logStream @1 () -> (stream :LogStream);
  daemonControl @2 () -> (control :DaemonControl);
  swarmControl @3 () -> (control :SwarmControl);
  mailboxIngress @4 () -> (ingress :MailboxIngress);
  archonControl @5 () -> (control :ArchonControl);
}

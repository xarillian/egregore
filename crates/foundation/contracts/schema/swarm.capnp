@0xc7a3b49d8e21f052;

using Common = import "common.capnp";

enum PollingState {
  polling @0;
  paused @1;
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

struct ActivityMarkRecord {
  terminal @0 :Text;
  state @1 :Text;
  hasStatusMessage @2 :Bool;
  statusMessage @3 :Text;
  hasForeground @4 :Bool;
  foreground @5 :Text;
  since @6 :UInt64;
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

interface DaemonControl {
  pollingState @0 () -> (state :PollingState);
  setPollingState @1 (state :PollingState, updatedAt :UInt64) -> ();
  requestShutdown @2 () -> ();
}

interface SwarmControl {
  send @0 (terminal :Text, text :Text) -> ();
  killAndRemove @1 (terminal :Text) -> ();
}

interface SwarmService {
  observer @0 () -> (observer :SwarmObserver);
  logStream @1 () -> (stream :LogStream);
  daemonControl @2 () -> (control :DaemonControl);
  swarmControl @3 () -> (control :SwarmControl);
}

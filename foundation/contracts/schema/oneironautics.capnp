@0xa7d3e94b61c2085f;

struct SessionRecord {
  id @0 :Text;
  harness @1 :Text;
  project @2 :Text;
  title @3 :Text;
  hasTitle @4 :Bool;
  parentSessionId @5 :Text;
  hasParentSessionId @6 :Bool;
  startedAt @7 :Text;
  hasStartedAt @8 :Bool;
  endedAt @9 :Text;
  hasEndedAt @10 :Bool;
  events @11 :Int64;
  firstPrompt @12 :Text;
  hasFirstPrompt @13 :Bool;
}

struct NoteRecord {
  id @0 :Int64;
  project @1 :Text;
  note @2 :Text;
  writtenAt @3 :Text;
  hasSupersededBy @4 :Bool;
  supersededBy @5 :Int64;
  sources @6 :List(Int64);
}

struct PinnedNoteRecord {
  id @0 :Int64;
  project @1 :Text;
  note @2 :Text;
  writtenAt @3 :Text;
  sources @4 :List(Int64);
  pinnedAt @5 :Text;
  hasExpiresAt @6 :Bool;
  expiresAt @7 :Text;
}

struct SalienceSignalRecord {
  dimension @0 :Text;
  target @1 :Text;
  opens @2 :Int64;
  replies @3 :Int64;
  reactions @4 :Int64;
  skips @5 :Int64;
  dismissals @6 :Int64;
  snoozes @7 :Int64;
  dwellMs @8 :Int64;
  impressions @9 :Int64;
  score @10 :Float64;
  updatedAt @11 :Text;
}

struct DreamRunRecord {
  id @0 :Int64;
  ranAt @1 :Text;
  fromSeq @2 :UInt64;
  toSeq @3 :UInt64;
  eventsIngested @4 :Int64;
  hasProposalId @5 :Bool;
  proposalId @6 :Text;
  hasRationale @7 :Bool;
  rationale @8 :Text;
}

struct RoleUsageRecord {
  project @0 :Text;
  role @1 :Text;
  harness @2 :Text;
  model @3 :Text;
  requests @4 :Int64;
  inputTokens @5 :Int64;
  cacheReadTokens @6 :Int64;
  cacheWriteTokens @7 :Int64;
  outputTokens @8 :Int64;
}

struct SessionContextRecord {
  sessionId @0 :Text;
  project @1 :Text;
  role @2 :Text;
  harness @3 :Text;
  requests @4 :Int64;
  hasFirstContext @5 :Bool;
  firstContext @6 :Int64;
  maxContext @7 :Int64;
}

interface MemoryReader {
  listSessions @0 (project :Text, since :Text, limit :UInt32) -> (sessions :List(SessionRecord));
  readNote @1 (noteId :Int64) -> (note :NoteRecord, found :Bool);
  pinnedNotes @2 (project :Text, nowIso :Text, limit :UInt32) -> (notes :List(PinnedNoteRecord));
  salienceSignals @3 (dimension :Text, limit :UInt32) -> (signals :List(SalienceSignalRecord));
  recentDreamRuns @4 (limit :UInt32) -> (runs :List(DreamRunRecord));
}

interface NoteWriter {
  writeNote @0 (
    project :Text,
    note :Text,
    sources :List(Int64),
    hasSupersedesId :Bool,
    supersedesId :Int64,
    sessionId :Text,
    at :Text
  ) -> (written :NoteRecord);
  pinNote @1 (
    noteId :Int64,
    pinnedAt :Text,
    hasExpiresAt :Bool,
    expiresAt :Text,
    nowIso :Text
  ) -> (note :NoteRecord);
  forgetNote @2 (noteId :Int64) -> (forgot :Bool);
}

interface TokenUsageReader {
  usageByRole @0 (project :Text) -> (rows :List(RoleUsageRecord));
  sessionContexts @1 (project :Text, limit :UInt32) -> (rows :List(SessionContextRecord));
}

interface OneironauticsService {
  memoryReader @0 () -> (reader :MemoryReader);
  noteWriter @1 () -> (writer :NoteWriter);
  tokenUsageReader @2 () -> (reader :TokenUsageReader);
}

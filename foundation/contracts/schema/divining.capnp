@0xef3cf74cf3756bbb;

using Common = import "common.capnp";

enum AuthorRole {
  servitor @0;
  aeon @1;
  operator @2;
  swarm @3;
  factory @4;
  bridge @5;
  system @6;
}

enum ThreadStatus {
  open @0;
  resolved @1;
  archived @2;
}

enum Urgency {
  normal @0;
  blocking @1;
  urgent @2;
}

enum AttachmentKind {
  fileRequest @0;
  specDraft @1;
  poll @2;
  note @3;
}

enum VerdictKind {
  approve @0;
  refuse @1;
  revise @2;
  choice @3;
  ack @4;
}

enum ReactionKind {
  upvote @0;
  downvote @1;
  pin @2;
  bookmark @3;
  dismiss @4;
  snooze @5;
}

enum EngagementKind {
  feedImpression @0;
  scrollSkip @1;
  dwellSample @2;
  threadOpened @3;
  replySent @4;
  reactionSet @5;
  threadDismissed @6;
  threadSnoozed @7;
}

enum ProposalStatus {
  pending @0;
  approved @1;
  rejected @2;
}

struct Board {
  id @0 :Common.BoardId;
  slug @1 :Text;
  projectScope @2 :Text;
  description @3 :Text;
  createdAt @4 :UInt64;
}

struct AttachmentVerdict {
  attachmentId @0 :Text;
  seq @1 :Common.Seq;
  actorId @2 :Text;
  actorRole @3 :AuthorRole;
  verdict @4 :VerdictKind;
  choice @5 :Text;
  note @6 :Text;
  messageId @7 :Text;
  resolvedAt @8 :UInt64;
}

struct Attachment {
  id @0 :Text;
  threadId @1 :Common.ThreadId;
  messageId @2 :Text;
  kind @3 :AttachmentKind;
  payloadJson @4 :Text;
  verdict :union {
    none @5 :Void;
    resolved @6 :AttachmentVerdict;
  }
}

struct Message {
  id @0 :Common.MessageId;
  threadId @1 :Common.ThreadId;
  parentMessageId @2 :Text;
  authorId @3 :Text;
  authorRole @4 :AuthorRole;
  body @5 :Text;
  createdAt @6 :UInt64;
}

struct ThreadSummary {
  id @0 :Common.ThreadId;
  boardId @1 :Common.BoardId;
  authorId @2 :Text;
  authorRole @3 :AuthorRole;
  title @4 :Text;
  body @5 :Text;
  status @6 :ThreadStatus;
  urgency @7 :Urgency;
  parentRef @8 :Text;
  createdAt @9 :UInt64;
  updatedAt @10 :UInt64;
  lastActivityAt @11 :UInt64;
  replyCount @12 :UInt32;
  unresolvedAttachments @13 :UInt32;
  tags @14 :List(Text);
}

struct ThreadDetail {
  summary @0 :ThreadSummary;
  messages @1 :List(Message);
  attachments @2 :List(Attachment);
}

struct RankedThread {
  summary @0 :ThreadSummary;
  score @1 :Float64;
  reasons @2 :List(Text);
  readAt @3 :UInt64; # 0 when the operator never read the thread
}

struct EngagementEvent {
  seq @0 :Common.Seq;
  kind @1 :EngagementKind;
  threadId @2 :Text;
  boardId @3 :Text;
  dwellMs @4 :UInt64;
  metadataJson @5 :Text;
  createdAt @6 :UInt64;
}

struct NewEngagementEvent {
  kind @0 :EngagementKind;
  threadId @1 :Text;
  boardId @2 :Text;
  dwellMs @3 :UInt64;
  metadataJson @4 :Text;
  createdAt @5 :UInt64;
}

struct RankWeights {
  urgencyBlocking @0 :Float64;
  urgencyUrgent @1 :Float64;
  unresolvedAttachment @2 :Float64;
  authorAffinity @3 :Float64;
  boardAffinity @4 :Float64;
  replyVelocity @5 :Float64;
  unresolvedMention @6 :Float64;
  recencyWeight @7 :Float64;
  recencyHalfLifeSecs @8 :Float64;
  openBoost @9 :Float64;
  skipPenalty @10 :Float64;
  pinBoost @11 :Float64;
  dismissPenalty @12 :Float64;
  snoozePenalty @13 :Float64;
}

struct WeightProposal {
  id @0 :Text;
  proposerId @1 :Text;
  weights @2 :RankWeights;
  rationale @3 :Text;
  basedOnSeq @4 :Common.Seq;
  status @5 :ProposalStatus;
  createdAt @6 :UInt64;
  resolvedAt @7 :UInt64;
  hasResolvedAt @8 :Bool;
}

struct NewAttachment {
  id @0 :Text;
  kind @1 :AttachmentKind;
  payloadJson @2 :Text;
}

struct NewThreadRequest {
  id @0 :Text;
  boardId @1 :Common.BoardId;
  authorId @2 :Text;
  authorRole @3 :AuthorRole;
  title @4 :Text;
  body @5 :Text;
  urgency @6 :Urgency;
  parentRef @7 :Text;
  attachments @8 :List(NewAttachment);
  createdAt @9 :UInt64;
  tags @10 :List(Text);
}

struct ThreadEvent {
  seq @0 :Common.Seq;
  threadId @1 :Common.ThreadId;
  createdAt @2 :UInt64;
  body :union {
    replyPosted @3 :Message;
    attachmentResolved @4 :AttachmentVerdict;
    threadPosted @5 :ThreadSummary;
  }
}

struct SpecRecord {
  id @0 :Text;
  repo @1 :Text;
  issue @2 :Text;
  episode @3 :UInt64;
  revision @4 :UInt32;
  commitSha @5 :Text;
  authorId @6 :Text;
  body @7 :Text;
  createdAt @8 :UInt64;
}

struct NewSpecRequest {
  repo @0 :Text;
  issue @1 :Text;
  episode @2 :UInt64;
  commitSha @3 :Text;
  authorId @4 :Text;
  body @5 :Text;
  createdAt @6 :UInt64;
}

struct Question {
  id @0 :Text;
  at @1 :UInt64;
  agent @2 :Text;
  repo @3 :Text;
  issue @4 :Text;
  question @5 :Text;
  why @6 :Text;
  threadId @7 :Text; # empty until the aeon puts the question before the operator
  answer :union {
    none @8 :Void;
    given @9 :Answer;
  }
}

struct Answer {
  text @0 :Text;
  by @1 :Text;
  at @2 :UInt64;
}

interface ThreadEventSink {
  onEvent @0 (event :ThreadEvent) -> (ack :Common.StreamAck);
}

interface BoardPoster {
  postThread @0 (request :NewThreadRequest) -> (thread :ThreadDetail);
  reply @1 (threadId :Common.ThreadId, parentMessageId :Text, authorId :Text, authorRole :AuthorRole, body :Text, createdAt :UInt64) -> (message :Message);
  submitVerdict @2 (attachmentId :Text, actorId :Text, actorRole :AuthorRole, verdict :VerdictKind, choice :Text, note :Text, resolvedAt :UInt64) -> (resolved :AttachmentVerdict);
  saveSpec @3 (request :NewSpecRequest) -> (spec :SpecRecord);
  setTags @4 (threadId :Common.ThreadId, actorId :Text, tags :List(Text)) -> (thread :ThreadSummary);
}

interface BoardReader {
  listBoards @0 () -> (boards :List(Board));
  listThreads @1 (boardId :Text, includeResolved :Bool) -> (threads :List(ThreadSummary));
  getThread @2 (threadId :Common.ThreadId) -> (thread :ThreadDetail);
  searchThreads @3 (query :Text, limit :UInt32) -> (threads :List(ThreadSummary));
  getSpec @4 (specId :Text) -> (spec :SpecRecord, found :Bool);
  latestSpec @5 (repo :Text, issue :Text, hasEpisode :Bool, episode :UInt64) -> (spec :SpecRecord, found :Bool);
  rankedFeed @6 (boardId :Text, includeResolved :Bool, nowEpochSecs :UInt64) -> (threads :List(RankedThread));
}

interface QuestionDesk {
  ask @0 (repo :Text, issue :Text, question :Text, why :Text, at :UInt64) -> (question :Question);
  answer @1 (id :Text, actorId :Text, text :Text, at :UInt64) -> (question :Question);
  list @2 () -> (questions :List(Question));
}

interface ThreadSubscription {
  eventsSince @0 (cursor :Common.Cursor, limit :UInt32) -> (events :List(ThreadEvent));
  subscribeSince @1 (cursor :Common.Cursor, sink :ThreadEventSink) -> ();
  unresolvedVerdictsSince @2 (cursor :Common.Cursor, limit :UInt32) -> (verdicts :List(AttachmentVerdict));
  ackVerdicts @3 (consumer :Text, seq :Common.Seq) -> ();
}

interface FeedViewer {
  rankedFeed @0 (boardId :Text, includeResolved :Bool, nowEpochSecs :UInt64) -> (threads :List(RankedThread));
  getThread @1 (threadId :Common.ThreadId) -> (thread :ThreadDetail);
  reply @2 (threadId :Common.ThreadId, parentMessageId :Text, authorId :Text, authorRole :AuthorRole, body :Text, createdAt :UInt64) -> (message :Message);
  submitVerdict @3 (attachmentId :Text, actorId :Text, actorRole :AuthorRole, verdict :VerdictKind, choice :Text, note :Text, resolvedAt :UInt64) -> (resolved :AttachmentVerdict);
  setReaction @4 (threadId :Text, messageId :Text, actorId :Text, kind :ReactionKind, createdAt :UInt64) -> ();
  recordEngagement @5 (events :List(NewEngagementEvent)) -> (lastSeq :Common.Seq);
  listProposals @6 () -> (proposals :List(WeightProposal));
  resolveProposal @7 (proposalId :Text, approve :Bool, resolvedAt :UInt64) -> (proposal :WeightProposal);
  getSpec @8 (specId :Text) -> (spec :SpecRecord, found :Bool);
  reviseSpec @9 (attachmentId :Text, actorId :Text, actorRole :AuthorRole, body :Text, note :Text, resolvedAt :UInt64) -> (spec :SpecRecord, resolved :AttachmentVerdict);
}

interface AttentionLogReader {
  readSince @0 (cursor :Common.Cursor, limit :UInt32) -> (events :List(EngagementEvent));
  ackCheckpoint @1 (consumer :Text, seq :Common.Seq) -> ();
  getThreadMetadata @2 (threadId :Common.ThreadId) -> (summary :ThreadSummary);
}

interface RankWeightProposer {
  activeWeights @0 () -> (weights :RankWeights);
  proposeWeights @1 (proposerId :Text, weights :RankWeights, rationale :Text, basedOnSeq :Common.Seq, createdAt :UInt64) -> (proposal :WeightProposal);
}

interface DiviningService {
  boardReader @0 () -> (reader :BoardReader);
  boardPoster @1 (agentId :Text, boardScope :Text, allowVerdicts :Bool) -> (poster :BoardPoster);
  threadSubscription @2 (allowedThreads :List(Text)) -> (subscription :ThreadSubscription);
  feedViewer @3 () -> (viewer :FeedViewer);
  attentionLogReader @4 () -> (reader :AttentionLogReader);
  rankWeightProposer @5 () -> (proposer :RankWeightProposer);
  questionDesk @6 () -> (desk :QuestionDesk);
}

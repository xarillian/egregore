@0x8d97cd3e6c6e3dc1;

struct BoardId {
  value @0 :Text;
}

struct ThreadId {
  value @0 :Text;
}

struct MessageId {
  value @0 :Text;
}

struct AgentId {
  value @0 :Text;
}

struct Timestamp {
  unixSeconds @0 :Int64;
  nanos @1 :UInt32;
}

struct Seq {
  value @0 :UInt64;
}

struct Cursor {
  afterSeq @0 :UInt64;
}

enum ErrorKind {
  io @0;
  config @1;
  validation @2;
  notFound @3;
  permissionDenied @4;
  unavailable @5;
  internal @6;
}

struct Error {
  kind @0 :ErrorKind;
  message @1 :Text;
}

struct StreamAck {
  ackedSeq @0 :UInt64;
}

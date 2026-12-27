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

struct Seq {
  value @0 :UInt64;
}

struct Cursor {
  afterSeq @0 :UInt64;
}

struct StreamAck {
  ackedSeq @0 :UInt64;
}

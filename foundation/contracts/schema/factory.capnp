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

interface FactoryService {
  graphViewer @0 () -> (viewer :GraphViewer);
}

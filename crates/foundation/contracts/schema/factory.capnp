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

# Runs the issue commands of one servitor. `issue` is the identifier as the servitor typed it, and each result carries
# it as the tracker writes it.
interface IssueDesk {
  submitSpec @0 (repo :Text, issue :Text, spec :Text) -> (issue :Text);
  blockSpec @1 (repo :Text, issue :Text, reason :Text) -> (issue :Text);
  resolveIssue @2 (repo :Text, issue :Text, comment :Text) -> (issue :Text);
  # Whether this servitor is asked to stop, so its stop hook lets its turn end with work unfinished.
  stopAsked @3 () -> (asked :Bool);
}

interface FactoryService {
  graphViewer @0 () -> (viewer :GraphViewer);
}

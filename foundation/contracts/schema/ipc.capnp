@0x9c5efb05b8daf2d2;

interface Ping {
  ping @0 (message :Text) -> (reply :Text);
  scope @1 (label :Text) -> (scoped :ScopedPing);
}

interface ScopedPing {
  ping @0 (message :Text) -> (reply :Text);
}

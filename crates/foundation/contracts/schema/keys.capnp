@0xd5a1c3f47e9b2086;

# The daemon's desk for its own secrets, on `keys.sock`. Only egregore's window calls it. No answer holds the value of a
# secret. A secret goes by the name of its environment variable, such as `TYPESAFE_API_KEY`.

enum PasswordManager {
  onePassword @0;
  bitwarden @1;
}

struct KeySource {
  union {
    environment @0 :Void;
    # The value is written in `secrets.env`.
    secretsFile @1 :Void;
    # `secrets.env` holds a reference to a password manager's item.
    reference :group {
      manager @2 :PasswordManager;
      text @3 :Text;
    }
    keyring @4 :Void;
    ghLogin @5 :Void;
  }
}

enum KeyState {
  set @0;
  missing @1;
  # A password manager holds the key, and the daemon has not read it.
  locked @2;
  # No source holds the key, and nothing needs it.
  unneeded @3;
}

# What stops without a key.
enum KeyLoss {
  agents @0;
  triage @1;
  snags @2;
  # Approve in the window, which posts a review in the name of the operator.
  approvals @3;
}

struct KeyNeed {
  project @0 :Text;
  loss @1 :KeyLoss;
}

struct KeyRow {
  name @0 :Text;
  needs @1 :List(KeyNeed);
  state @2 :KeyState;
  hasSource @3 :Bool;
  # The source in force.
  source @4 :KeySource;
  # The sources that also hold the key and that `source` overrides, first to last.
  overrides @5 :List(KeySource);
  # Why the password manager of `unread` could not be read. Empty when it was not tried.
  failure @6 :Text;
  hasUnread @7 :Bool;
  # The password manager reference that comes before `source`, while the daemon has not read it.
  unread @8 :KeySource;
}

enum KeyChangeKind {
  saved @0;
  removed @1;
}

# The last change to a key, while it can be undone.
struct KeyChange {
  id @0 :UInt64;
  name @1 :Text;
  kind @2 :KeyChangeKind;
  undoUntilMs @3 :UInt64;
}

struct KeyPage {
  rows @0 :List(KeyRow);
  hasRequest @1 :Bool;
  # The password manager that the start waits for.
  request @2 :PasswordManager;
  hasChange @3 :Bool;
  change @4 :KeyChange;
}

enum UnlockResult {
  unlocked @0;
  refused @1;
  failed @2;
}

interface KeyDesk {
  page @0 () -> (page :KeyPage);

  # Keeps `text` as the key `name`: a value in the system keyring, a password manager reference in `secrets.env`.
  save @1 (name :Text, text :Text) -> ();

  # Removes the key from the system keyring and from `secrets.env`.
  remove @2 (name :Text) -> ();

  # Puts back what the change `id` replaced. Fails when its time is over, or when `secrets.env` changed since.
  undo @3 (id :UInt64) -> ();

  # Unlocks `manager` and reads the keys that are needed from it. `password` is empty for 1Password, which asks for an
  # approval of its own. `reason` says why the password manager failed for another reason than the password.
  unlock @4 (manager :PasswordManager, password :Text) -> (result :UnlockResult, reason :Text);

  # Lets the start go on without `manager`.
  skip @5 (manager :PasswordManager) -> ();
}

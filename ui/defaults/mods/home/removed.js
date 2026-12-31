// Which projects have issues that the operator removed from the queue.
import { issueChanges, issuesOutsideQueue } from "egregore";

export class Removed {
  constructor() {
    this.key = null;
    this.projects = new Set();
  }

  has(project) {
    return this.projects.has(project);
  }

  // Reads again when an issue changed, and when the daemon starts or stops. A failed read shows no issue as removed.
  read(isRunning, cx) {
    const key = JSON.stringify([isRunning, issueChanges().changes.map(({ id, state }) => [id, state])]);
    if (key === this.key) return;
    this.key = key;
    // Another view can be the running one here, and would own the `cx` of the new task. The given `cx` redraws Home.
    cx.spawn(async () => {
      const outside = await issuesOutsideQueue("").catch(() => []);
      if (key !== this.key) return;
      this.projects = new Set(outside.filter(({ is_removed }) => is_removed).map(({ project }) => project));
      cx.notify();
    });
  }

  // Reads again when the panel opens next.
  forget() {
    this.key = null;
  }
}

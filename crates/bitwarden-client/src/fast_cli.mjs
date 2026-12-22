// Loaded into the npm CLI with node --import. It removes two waits and leaves the CLI's work unchanged.
import { createRequire } from "node:module";

// 1. The CLI locks data.json for every single read and write. Its own concurrent requests collide and
// then sleep 100-250 ms per retry. Queue them instead; each one still takes the real file lock.
try {
  const lockfile = createRequire(process.argv[1])("proper-lockfile");
  const lock = lockfile.lock;
  let previous = Promise.resolve();
  lockfile.lock = (...args) => {
    const acquired = previous.then(() => lock(...args));
    const { promise, resolve } = Promise.withResolvers();
    previous = promise;
    return acquired.then(
      (release) => () => release().finally(resolve),
      (error) => {
        resolve();
        throw error;
      },
    );
  };
} catch {
  // A CLI version without this dependency simply keeps its own behavior.
}

// 2. After printing its result, the CLI stays alive for two more seconds because RxJS cache-expiry
// intervals hold the event loop. Once output starts, intervals no longer hold it. Pending file and
// pipe writes still do, so the CLI finishes them and exits by itself.
const startInterval = globalThis.setInterval;
const intervals = new Set();
let printed = false;
globalThis.setInterval = (...args) => {
  const interval = startInterval(...args);
  if (printed) interval.unref();
  else intervals.add(interval);
  return interval;
};
const write = process.stdout.write;
process.stdout.write = function (...args) {
  printed = true;
  for (const interval of intervals) interval.unref();
  intervals.clear();
  return write.apply(this, args);
};

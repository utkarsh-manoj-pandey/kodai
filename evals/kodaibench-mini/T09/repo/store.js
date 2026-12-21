export function readValue(key, cb) {
  setTimeout(() => {
    if (!key) {
      cb(new Error("empty key"));
    } else {
      cb(null, `val:${key}`);
    }
  }, 5);
}

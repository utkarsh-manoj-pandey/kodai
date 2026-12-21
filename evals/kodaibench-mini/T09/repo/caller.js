import { readValue } from "./store.js";

export function fetchUpper(key) {
  return new Promise((resolve, reject) => {
    readValue(key, (err, val) => {
      if (err) reject(err);
      else resolve(val.toUpperCase());
    });
  });
}

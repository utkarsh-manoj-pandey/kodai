export type User = { name: string; email: string };
export type CreateUserResult =
  | { ok: true; user: User }
  | { ok: false; error: string };

export function createUser(name: string, email: string): CreateUserResult {
  return { ok: true, user: { name, email } };
}

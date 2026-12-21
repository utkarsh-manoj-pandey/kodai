export async function fetchName(id: number): Promise<string> {
  await new Promise((r) => setTimeout(r, 5));
  return id === 1 ? "Kodai" : "Guest";
}

export async function loadGreeting(id: number): Promise<string> {
  const name = fetchName(id);
  return `Hello, ${name}!`;
}

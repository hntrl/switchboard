/** The GitHub events of docs/guide/review-pull-requests.md. */
export interface GitHubEvent {
  event: string;
  number: string;
  sender: string;
}

/** What the subscription on that page selects. */
export const forClaude = ({ sender }: GitHubEvent) => sender === "acme-codex";

const names: Record<string, string> = {
  ada: "Ada",
  "acme-codex": "Codex",
  "acme-claude": "Claude",
};

/** An event in words, such as "Codex opened 102". */
export function describe({ event, number, sender }: GitHubEvent): string {
  const did = event.endsWith(".opened")
    ? "opened"
    : event.endsWith(".submitted")
      ? "reviewed"
      : "pushed to";
  return `${names[sender] ?? sender} ${did} #${number}`;
}

// The web API the recorder app serves (plan: "Web API contract"). The session is an HttpOnly cookie the server sets;
// the page stores nothing itself.

export type Status = {
  recording: boolean;
  busy: boolean;
  elapsed_s: number;
  name: string | null;
  may_start: boolean;
  can_start_here: boolean;
};

export type Recording = { name: string; size_bytes: number; modified_unix: number };

export type Settings = {
  audio: string;
  codec: string;
  quality: string;
  fps: number;
  record_mode: string;
  mic: string;
  webcam: boolean;
  webcam_corner: string;
  webcam_size: string;
  webcam_shape: string;
  webcam_mirror: boolean;
  clicks: boolean;
  click_highlight: boolean;
  auto_transcript: boolean;
  language: string;
};

export type SettingsReply = { settings: Settings; mics: { id: string; name: string }[] };

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

async function call<T>(method: string, path: string, body?: unknown, timeoutMs = 10_000): Promise<T> {
  const res = await fetch(path, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    credentials: "same-origin",
    signal: AbortSignal.timeout(timeoutMs),
  });
  if (!res.ok) {
    const reply = await res.json().catch(() => null);
    throw new ApiError(res.status, reply?.error ?? `The PC answered ${res.status}`);
  }
  return (res.status === 204 ? undefined : await res.json()) as T;
}

export const api = {
  pair: (code: string, name: string) => call<{ confirm: string }>("POST", "/api/pair", { code, name }),
  // Blocks until the owner answers on the PC (60 s on the server).
  pairWait: (code: string) => call<void>("POST", "/api/pair/wait", { code }, 65_000),
  // Short: a sleeping PC must turn into "offline" quickly.
  status: () => call<Status>("GET", "/api/status", undefined, 4_000),
  // The PC may be showing the screen picker.
  start: () => call<{ name: string }>("POST", "/api/record/start", {}, 75_000),
  stop: () => call<{ name: string }>("POST", "/api/record/stop", {}, 30_000),
  files: () => call<{ recordings: Recording[] }>("GET", "/api/files"),
  settings: () => call<SettingsReply>("GET", "/api/settings"),
  patchSettings: (patch: Partial<Settings>) => call<SettingsReply>("PATCH", "/api/settings", patch),
};

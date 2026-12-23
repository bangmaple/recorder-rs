import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import App from "./App";
import { api, ApiError, type Settings, type Status } from "./api";

vi.mock("./api", async (original) => ({
  ...(await original<typeof import("./api")>()),
  api: {
    pair: vi.fn(),
    pairWait: vi.fn(),
    status: vi.fn(),
    start: vi.fn(),
    stop: vi.fn(),
    files: vi.fn(),
    settings: vi.fn(),
    patchSettings: vi.fn(),
  },
}));

const idle: Status = { recording: false, busy: false, elapsed_s: 0, name: null, may_start: true, can_start_here: true };
const rec: Status = { ...idle, recording: true, elapsed_s: 761, name: "clip.mp4" };
const settings: Settings = {
  audio: "both", codec: "hevc", quality: "high", fps: 60, record_mode: "fullscreen", mic: "", webcam: false,
  webcam_corner: "br", webcam_size: "m", webcam_shape: "circle", webcam_mirror: true, clicks: true,
  click_highlight: false, auto_transcript: false, language: "en",
};
let visibility: DocumentVisibilityState = "visible";

const tick = (ms = 0) => act(() => vi.advanceTimersByTimeAsync(ms));
const button = (name: RegExp) => screen.getByRole("button", { name }) as HTMLButtonElement;
const openTab = async (name: string) => {
  fireEvent.mouseDown(screen.getByRole("tab", { name }), { button: 0 });
  await tick();
};
async function open() {
  render(<App />);
  await tick();
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  visibility = "visible";
  vi.spyOn(document, "visibilityState", "get").mockImplementation(() => visibility);
  history.replaceState(null, "", "/");
  vi.mocked(api.status).mockReset().mockResolvedValue(idle);
  vi.mocked(api.start).mockReset();
  vi.mocked(api.pair).mockReset();
  vi.mocked(api.pairWait).mockReset();
  vi.mocked(api.files).mockReset().mockResolvedValue({ recordings: [] });
  vi.mocked(api.settings).mockReset().mockResolvedValue({ settings, mics: [] });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

test("pairs_then_clears_hash", async () => {
  history.replaceState(null, "", "/#pair=abc123");
  vi.mocked(api.pair).mockResolvedValue({ confirm: "4821" });
  let allow!: () => void;
  vi.mocked(api.pairWait).mockReturnValue(new Promise<void>((r) => (allow = r)));
  await open();
  expect(api.pair).toHaveBeenCalledTimes(1);
  expect(vi.mocked(api.pair).mock.calls[0][0]).toBe("abc123");
  screen.getByText("Confirm on the PC");
  screen.getByLabelText("Code 4 8 2 1");
  allow();
  await tick();
  expect(location.hash).toBe("");
  screen.getByRole("tab", { name: "Home" });
});

test("failed_poll_shows_offline_not_rec", async () => {
  vi.mocked(api.status).mockResolvedValue(rec);
  await open();
  screen.getByText("00:12:41");
  vi.mocked(api.status).mockRejectedValue(new TypeError("Failed to fetch"));
  await tick(2000);
  screen.getByText("offline");
  expect(screen.queryByText("00:12:41")).toBeNull();
  expect(screen.queryByRole("button", { name: /stop/i })).toBeNull();
});

test("unpaired_on_401", async () => {
  vi.mocked(api.status).mockRejectedValue(new ApiError(401, "not paired"));
  await open();
  screen.getByText("Not paired. Scan the QR on the PC.");
});

test("record_needs_confirm_and_disables_while_pending", async () => {
  vi.mocked(api.start).mockReturnValue(new Promise(() => {}));
  await open();
  fireEvent.click(button(/record/i));
  screen.getByText("Start recording the PC screen and microphone?");
  expect(api.start).not.toHaveBeenCalled();
  const confirm = button(/start recording/i);
  fireEvent.click(confirm);
  fireEvent.click(confirm);
  await tick();
  expect(api.start).toHaveBeenCalledTimes(1);
  expect(button(/record/i).disabled).toBe(true);
  expect(screen.queryByText("waiting for the PC")).toBeNull();
  await tick(3000);
  screen.getByText("waiting for the PC");
});

test("record_greyed_without_right", async () => {
  vi.mocked(api.status).mockResolvedValue({ ...idle, may_start: false });
  await open();
  expect(button(/record/i).disabled).toBe(true);
  screen.getByText("allow on the PC");
  vi.mocked(api.status).mockResolvedValue({ ...idle, can_start_here: false });
  await tick(2000);
  expect(button(/record/i).disabled).toBe(true);
  screen.getByText("not available on this PC");
});

test("no_poll_when_hidden", async () => {
  vi.mocked(api.status).mockResolvedValue(rec);
  await open();
  visibility = "hidden";
  fireEvent(document, new Event("visibilitychange"));
  await tick(10_000);
  expect(api.status).toHaveBeenCalledTimes(1);
  // Coming back must not show the recording seen before the phone was put away.
  expect(screen.queryByText("00:12:41")).toBeNull();
  vi.mocked(api.status).mockResolvedValue(idle);
  visibility = "visible";
  fireEvent(document, new Event("visibilitychange"));
  await tick();
  expect(api.status).toHaveBeenCalledTimes(2);
});

test("file_name_with_markup_renders_as_text", async () => {
  const name = '<img src=x onerror="alert(1)">.mp4';
  vi.mocked(api.files).mockResolvedValue({ recordings: [{ name, size_bytes: 1_500_000, modified_unix: 1_700_000_000 }] });
  await open();
  await openTab("Files");
  screen.getByText(name);
  expect(document.querySelector("img")).toBeNull();
});

test("settings_locked_while_recording", async () => {
  vi.mocked(api.status).mockResolvedValue(rec);
  await open();
  await openTab("Settings");
  screen.getByText("Locked while recording");
  expect((screen.getByLabelText("Quality") as HTMLSelectElement).disabled).toBe(true);
  expect((screen.getByRole("switch", { name: "Webcam" }) as HTMLButtonElement).disabled).toBe(true);
  vi.mocked(api.status).mockResolvedValue(idle);
  await tick(2000);
  expect((screen.getByLabelText("Quality") as HTMLSelectElement).disabled).toBe(false);
});

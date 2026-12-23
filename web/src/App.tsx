import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Toaster } from "@/components/ui/sonner";
import { api, ApiError, type Status } from "./api";
import Files from "./screens/Files";
import Home from "./screens/Home";
import Pair, { NotPaired } from "./screens/Pair";
import SettingsScreen from "./screens/Settings";

export type Link = { state: "connecting" } | { state: "offline" } | { state: "online"; status: Status };

const pairCode = () => new URLSearchParams(location.hash.slice(1)).get("pair");

export default function App() {
  const [code, setCode] = useState(pairCode);
  const [unpaired, setUnpaired] = useState(false);

  // A QR opened in a tab that already shows the page only changes the hash.
  useEffect(() => {
    const onHash = () => {
      const next = pairCode();
      if (next) {
        setUnpaired(false);
        setCode(next);
      }
    };
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  const paired = (ok: boolean) => {
    history.replaceState(null, "", location.pathname);
    setUnpaired(!ok);
    setCode(null);
  };

  return (
    <div className="mx-auto min-h-dvh max-w-md">
      {code ? (
        <Pair key={code} code={code} onDone={paired} />
      ) : unpaired ? (
        <NotPaired />
      ) : (
        <Main onUnpaired={() => setUnpaired(true)} />
      )}
      <Toaster position="top-center" />
    </div>
  );
}

/** Polls the status every 2 s while the page is visible. A hidden page forgets what it saw, so it never shows a stale "REC". */
function useStatus(onUnpaired: () => void) {
  const [link, setLink] = useState<Link>({ state: "connecting" });
  const refresh = useRef(() => {});
  const unpaired = useRef(onUnpaired);
  unpaired.current = onUnpaired;

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>;
    let latest = 0;
    const poll = async () => {
      clearTimeout(timer);
      const mine = ++latest;
      if (document.visibilityState !== "visible") return;
      try {
        const status = await api.status();
        if (mine !== latest) return;
        setLink({ state: "online", status });
      } catch (e) {
        if (mine !== latest) return;
        if (e instanceof ApiError && e.status === 401) return unpaired.current();
        setLink({ state: "offline" });
      }
      timer = setTimeout(poll, 2000);
    };
    const onVisibility = () => {
      if (document.visibilityState === "visible") return void poll();
      latest++;
      clearTimeout(timer);
      setLink({ state: "connecting" });
    };
    refresh.current = () => void poll();
    document.addEventListener("visibilitychange", onVisibility);
    void poll();
    return () => {
      latest++;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, []);

  return { link, refresh: () => refresh.current() };
}

function Main({ onUnpaired }: { onUnpaired: () => void }) {
  const { link, refresh } = useStatus(onUnpaired);
  const fail = (e: unknown) => {
    if (e instanceof ApiError && e.status === 401) onUnpaired();
    else toast.error(e instanceof ApiError ? e.message : "No answer from the PC");
  };
  const status = link.state === "online" ? link.status : null;

  return (
    <Tabs defaultValue="home" className="min-h-dvh gap-0">
      <header className="flex items-center justify-between p-4">
        <h1 className="text-lg font-semibold">Recorder</h1>
        <span role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
          <span className={`size-2 rounded-full ${status ? "bg-green-500" : "bg-muted-foreground"}`} aria-hidden />
          {link.state}
        </span>
      </header>
      <main className="flex-1 px-4 pb-24">
        <TabsContent value="home">
          <Home status={status} refresh={refresh} fail={fail} />
        </TabsContent>
        <TabsContent value="files">
          <Files recording={status?.recording} fail={fail} />
        </TabsContent>
        <TabsContent value="settings">
          <SettingsScreen status={status} fail={fail} />
        </TabsContent>
      </main>
      <nav className="fixed inset-x-0 bottom-0 border-t bg-background p-2 pb-[max(0.5rem,env(safe-area-inset-bottom))]">
        <TabsList className="mx-auto !h-12 w-full max-w-md">
          <TabsTrigger value="home">Home</TabsTrigger>
          <TabsTrigger value="files">Files</TabsTrigger>
          <TabsTrigger value="settings">Settings</TabsTrigger>
        </TabsList>
      </nav>
    </Tabs>
  );
}

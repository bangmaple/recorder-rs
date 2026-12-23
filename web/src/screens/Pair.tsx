import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { api, ApiError } from "../api";

// What the owner reads in the PC's "Pair <name>?" dialog.
function deviceName() {
  const ua = navigator.userAgent;
  return ["iPhone", "iPad", "Android"].find((kind) => ua.includes(kind)) ?? "Browser";
}

export default function Pair({ code, onDone }: { code: string; onDone: (ok: boolean) => void }) {
  const [confirm, setConfirm] = useState<string | null>(null);
  const sent = useRef(false);

  useEffect(() => {
    if (sent.current) return; // the code works once
    sent.current = true;
    (async () => {
      try {
        setConfirm((await api.pair(code, deviceName())).confirm);
        await api.pairWait(code);
        onDone(true);
      } catch (e) {
        toast.error(e instanceof ApiError && e.status !== 403 ? e.message : "Pairing failed");
        onDone(false);
      }
    })();
  }, [code, onDone]);

  return (
    <main className="p-4">
      <Card>
        <CardHeader>
          <CardTitle>
            <h1>Recorder</h1>
          </CardTitle>
        </CardHeader>
        <CardContent className="space-y-4 text-center">
          {confirm ? (
            <>
              <p>Confirm on the PC</p>
              <p className="font-mono text-5xl tracking-[0.3em]" aria-label={`Code ${[...confirm].join(" ")}`}>
                {confirm}
              </p>
              <p className="text-sm text-muted-foreground">waiting...</p>
            </>
          ) : (
            <p className="text-muted-foreground">Pairing...</p>
          )}
        </CardContent>
      </Card>
    </main>
  );
}

export function NotPaired() {
  return (
    <main className="p-4">
      <Card>
        <CardContent className="text-center">Not paired. Scan the QR on the PC.</CardContent>
      </Card>
    </main>
  );
}

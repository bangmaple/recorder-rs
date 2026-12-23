import { useEffect, useRef, useState } from "react";
import { Circle, Square } from "lucide-react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import { api, type Status } from "../api";

const clock = (s: number) => [s / 3600, (s / 60) % 60, s % 60].map((n) => String(Math.floor(n)).padStart(2, "0")).join(":");

type Props = { status: Status | null; refresh: () => void; fail: (e: unknown) => void };

export default function Home({ status, refresh, fail }: Props) {
  const [asking, setAsking] = useState(false);
  const [pending, setPending] = useState(false);
  const [slow, setSlow] = useState(false);
  const inFlight = useRef(false);

  useEffect(() => {
    if (!pending) return setSlow(false);
    const timer = setTimeout(() => setSlow(true), 3000);
    return () => clearTimeout(timer);
  }, [pending]);

  const send = async (request: () => Promise<unknown>) => {
    if (inFlight.current) return;
    inFlight.current = true;
    setPending(true);
    try {
      await request();
    } catch (e) {
      fail(e);
    } finally {
      inFlight.current = false;
      setPending(false);
      refresh();
    }
  };

  if (!status) return <p className="py-8 text-center text-muted-foreground">No status from the PC.</p>;

  const blocked = !status.can_start_here ? "not available on this PC" : !status.may_start ? "allow on the PC" : status.busy ? "the PC is busy" : null;

  return (
    <div className="space-y-4">
      <Card>
        <CardContent className="text-center">
          {status.recording ? (
            <>
              <p className="flex items-center justify-center gap-2 text-sm font-semibold text-destructive">
                <Circle className="size-3 fill-current" aria-hidden /> REC
              </p>
              <p className="font-mono text-4xl tabular-nums">{clock(status.elapsed_s)}</p>
              {status.name && <p className="mt-1 text-sm break-all text-muted-foreground">{status.name}</p>}
            </>
          ) : (
            <p className="text-muted-foreground">Not recording</p>
          )}
        </CardContent>
      </Card>
      {status.recording ? (
        <Button variant="destructive" className="h-16 w-full text-lg" disabled={pending} onClick={() => send(api.stop)}>
          <Square className="fill-current" /> Stop
        </Button>
      ) : (
        <Button className="h-16 w-full text-lg" disabled={pending || blocked !== null} onClick={() => setAsking(true)}>
          <Circle className="fill-current" /> Record
        </Button>
      )}
      <p className="text-center text-sm text-muted-foreground" aria-live="polite">
        {slow ? "waiting for the PC" : !status.recording && blocked}
      </p>
      <AlertDialog open={asking} onOpenChange={setAsking}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Start recording the PC screen and microphone?</AlertDialogTitle>
            <AlertDialogDescription>The PC shows that it is recording.</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => send(api.start)}>Start recording</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}

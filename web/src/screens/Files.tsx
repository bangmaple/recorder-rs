import { useEffect, useState } from "react";
import { Card, CardContent } from "@/components/ui/card";
import { api, type Recording } from "../api";

const size = (bytes: number) =>
  bytes < 1e6 ? `${Math.ceil(bytes / 1e3)} KB` : bytes < 1e9 ? `${(bytes / 1e6).toFixed(1)} MB` : `${(bytes / 1e9).toFixed(2)} GB`;

export default function Files({ recording, fail }: { recording: boolean | undefined; fail: (e: unknown) => void }) {
  const [files, setFiles] = useState<Recording[] | null>(null);

  // Again after a recording ends, or when the PC comes back.
  useEffect(() => {
    let current = true;
    api.files().then(
      (reply) => current && setFiles(reply.recordings),
      (e) => current && fail(e),
    );
    return () => {
      current = false;
    };
  }, [recording]);

  if (!files) return <p className="py-8 text-center text-muted-foreground">Loading...</p>;
  if (!files.length) return <p className="py-8 text-center text-muted-foreground">No recordings.</p>;
  return (
    <Card className="py-0">
      <CardContent className="px-4">
        <ul className="divide-y">
          {files.map((file) => (
            <li key={file.name} className="py-3">
              <p className="break-all">{file.name}</p>
              <p className="text-sm text-muted-foreground">
                {size(file.size_bytes)} · {new Date(file.modified_unix * 1000).toLocaleString("en-GB", { dateStyle: "medium", timeStyle: "short" })}
              </p>
            </li>
          ))}
        </ul>
      </CardContent>
    </Card>
  );
}

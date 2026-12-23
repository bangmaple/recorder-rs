import { useEffect, useState } from "react";
import { Card, CardContent } from "@/components/ui/card";
import { NativeSelect, NativeSelectOption } from "@/components/ui/native-select";
import { Switch } from "@/components/ui/switch";
import { api, type Settings, type SettingsReply, type Status } from "../api";

type Choices = [string, string][];
type SelectKey = "audio" | "mic" | "quality" | "fps" | "codec" | "record_mode" | "webcam_corner" | "webcam_size" | "webcam_shape" | "language";
type SwitchKey = "webcam" | "webcam_mirror" | "clicks" | "click_highlight" | "auto_transcript";
type Row = { key: SelectKey; label: string; choices: Choices } | { key: SwitchKey; label: string };

const rows: Row[] = [
  { key: "audio", label: "Sound", choices: [["none", "None"], ["system", "System"], ["mic", "Mic"], ["both", "System + Mic"]] },
  { key: "mic", label: "Mic", choices: [["", "System default"]] },
  { key: "quality", label: "Quality", choices: [["small", "Small"], ["balanced", "Balanced"], ["high", "High"]] },
  { key: "fps", label: "FPS", choices: [["30", "30"], ["60", "60"]] },
  { key: "codec", label: "Codec", choices: [["hevc", "HEVC"], ["h264", "H.264"], ["av1", "AV1"]] },
  { key: "record_mode", label: "Record", choices: [["fullscreen", "Fullscreen"]] },
  { key: "webcam", label: "Webcam" },
  { key: "webcam_corner", label: "Webcam corner", choices: [["tl", "Top left"], ["tr", "Top right"], ["bl", "Bottom left"], ["br", "Bottom right"]] },
  { key: "webcam_size", label: "Webcam size", choices: [["s", "Small"], ["m", "Medium"], ["l", "Large"]] },
  { key: "webcam_shape", label: "Webcam shape", choices: [["circle", "Circle"], ["rect", "Rectangle"]] },
  { key: "webcam_mirror", label: "Mirror webcam" },
  { key: "clicks", label: "Show clicks" },
  { key: "click_highlight", label: "Highlight clicks" },
  { key: "auto_transcript", label: "Auto transcript" },
  {
    key: "language",
    label: "Language",
    choices: [["system", "System"], ["en", "English"], ["vi", "Tiếng Việt"], ["fr", "Français"], ["zh-CN", "简体中文"], ["ja", "日本語"]],
  },
];

export default function SettingsScreen({ status, fail }: { status: Status | null; fail: (e: unknown) => void }) {
  const [reply, setReply] = useState<SettingsReply | null>(null);
  const [saving, setSaving] = useState(false);
  const recording = status ? status.recording || status.busy : undefined;
  const locked = recording !== false || saving;

  // Again when the PC comes back or finishes, because settings can change there.
  useEffect(() => {
    let current = true;
    api.settings().then(
      (next) => current && setReply(next),
      (e) => current && fail(e),
    );
    return () => {
      current = false;
    };
  }, [recording]);

  const change = async (patch: Partial<Settings>) => {
    setSaving(true);
    try {
      setReply(await api.patchSettings(patch));
    } catch (e) {
      fail(e);
    } finally {
      setSaving(false);
    }
  };

  if (!reply) return <p className="py-8 text-center text-muted-foreground">Loading...</p>;

  return (
    <div className="space-y-3">
      {recording && <p className="text-sm text-muted-foreground">Locked while recording</p>}
      <Card className="py-0">
        <CardContent className="divide-y px-4">
          {rows.map((row) => {
            const id = `set-${row.key}`;
            let control;
            if ("choices" in row) {
              const value = String(reply.settings[row.key]);
              let choices = row.key === "mic" ? [...row.choices, ...reply.mics.map((m): [string, string] => [m.id, m.name])] : row.choices;
              // Set on the PC to something a phone may not pick: show it rather than the first choice.
              if (!choices.some(([v]) => v === value)) choices = [...choices, [value, row.key === "mic" ? "Unavailable" : `${value} (set on the PC)`]];
              control = (
                <NativeSelect
                  id={id}
                  className="h-11 w-44 text-base"
                  disabled={locked}
                  value={value}
                  onChange={(e) => change({ [row.key]: row.key === "fps" ? Number(e.target.value) : e.target.value })}
                >
                  {choices.map(([v, label]) => (
                    <NativeSelectOption key={v} value={v}>
                      {label}
                    </NativeSelectOption>
                  ))}
                </NativeSelect>
              );
            } else {
              control = <Switch id={id} disabled={locked} checked={reply.settings[row.key]} onCheckedChange={(on) => change({ [row.key]: on })} />;
            }
            return (
              <div key={row.key} className="flex min-h-14 items-center justify-between gap-3 py-2">
                <label htmlFor={id} className="flex-1">
                  {row.label}
                </label>
                {control}
              </div>
            );
          })}
        </CardContent>
      </Card>
    </div>
  );
}

# dshow fixtures (SYNTHETIC)

Hand-written in the shape of ffmpeg 9 `-list_devices true -f dshow -i dummy` and `-list_options true -f dshow`
stderr; no real device was captured. Manual check M-3 replaces them with real captures (an HDMI card, a webcam,
a device that is busy, one blocked by the Windows camera privacy switch). The `busy`/`blocked` texts are UNVERIFIED.

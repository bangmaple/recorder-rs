# Updater test fixtures

Throwaway minisign keys and signatures for `src/update/verify.rs` tests. `test.pub` and `other.pub` are NOT the release key; their secret keys were deleted. Nothing here signs anything real.

Generated with minisign 0.12 (official `minisign-0.12-win64.zip`, jedisct1/minisign release 0.12, zip verified against the upstream public key RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3), in a temp dir outside the repo:

```
minisign -G -W -p test.pub  -s test.key  -f
minisign -G -W -p other.pub -s other.key -f
printf 'recorder-rs fixture blob' > blob.bin; printf 'another fixture blob' > other.bin; : > empty.bin
minisign -S    -s test.key  -m blob.bin  -t "recorder-rs 0.2.0" -x blob.bin.minisig
minisign -S    -s test.key  -m blob.bin  -t "recorder-rs 0.1.5" -x blob.bin.wrongcomment.minisig
minisign -S -l -s test.key  -m blob.bin  -t "recorder-rs 0.2.0" -x blob.bin.legacy.minisig
minisign -S    -s other.key -m blob.bin  -t "recorder-rs 0.2.0" -x blob.bin.otherkey.minisig
minisign -S    -s test.key  -m other.bin -t "recorder-rs 0.2.0" -x other.bin.minisig
minisign -S    -s test.key  -m empty.bin -t "recorder-rs 0.2.0" -x empty.bin.minisig
```

Byte-exact: `.gitattributes` marks these files `-text`.

Executable-shaped fixture (starts with `MZ`, so the real installer accepts it), a second throwaway key `mz.pub` (secret key deleted, not the release key), same minisign 0.12 as above:

```
minisign -G -W -p mz.pub -s mz.key -f
printf 'MZ recorder-rs fixture exe' > mz.bin
minisign -S -s mz.key -m mz.bin -t "recorder-rs 0.2.0" -x mz.bin.minisig
minisign -S -s mz.key -m mz.bin -t "recorder-rs 0.1.5" -x mz.bin.old.minisig
```

Symlink tests (`flow`, `install`) skip with a message when the host may not create symlinks. Set `REQUIRE_SYMLINK=1` to make that a failure instead (CI on a host with symlink rights).

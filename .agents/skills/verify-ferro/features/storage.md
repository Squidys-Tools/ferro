# Storage cleanup

Storage shows where the launcher's data root is and reclaims shared files no instance still needs. Cleanup removes orphaned store files, unused libraries, client jars and runtimes, then reports how many files and bytes were reclaimed. Open folder opens the data root in Explorer.

## Sub-features

- `cleanup`: scans the store and launch-plan references, deletes unreferenced shared files, and shows `Cleaned up N files, freeing X`.
- `open-folder`: opens the launcher data root.
- Demo coverage: the demo root deliberately contains four orphaned files (one store file, one library, one client jar and one runtime file), so cleanup has a deterministic nonzero result without touching files still used by instances.

## How to get to it (user POV)

Top bar -> Settings -> Storage, then Clean up or Open folder.

## Driving it with verify.ps1

Preconditions:

- `launch -Run $r -Demo`; doctor passes. Before the UI action, record the debris with `verify.ps1 cli` or a shell directory listing: `data/store/zz/orphan-mod.jar`, `data/libraries/demo/orphan-library.jar`, `data/versions/demo-unused/demo-unused.jar`, and `data/runtimes/orphan-runtime/bin/javaw.exe` exist.
- **Open.** `-Click 700,32`, then Storage around `-Click 90,240 -Shot 01-storage`.
- **Cleanup.** The Clean up button is the right-side control in the first row, around x=1020,y=137. Click it, wait, and screenshot the result row/toast.
- **Second view.** The four paths above are gone, while `data/instances` and the linked store content still exist. Save a directory listing plus `verify.ps1 cli -Run $r list` output in evidence.
- **Open folder.** Click the right-side button in the second row (around x=1010,y=210). This opens Explorer outside the automated window; proof is the click screenshot plus the path shown in the row.

## Gotchas

- Cleanup is asynchronous enough that the result text can appear a beat after the click; use `-Wait 1000` before the result shot.
- Demo regeneration restores the debris. Relaunching an existing run without `-Demo` preserves the post-cleanup state.
- Do not use cleanup on a real data root as a casual test; it deletes real unreferenced shared files by design.

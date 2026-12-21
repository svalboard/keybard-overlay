"""Starts the Python Overlay for a hand-off test or a measurement, without touching anything real.

    python python_overlay.py <overlay-host folder> <data folder> [its own arguments...]

Its code runs unchanged except for what is set here from outside:
- its settings folder and lock are in <data folder>, not the user's `Keybard Host` folder;
- it finds no boards, so it opens none (KBO_ONLY_SERIAL=<serial> lets it read that one test board);
- no window appears: Qt draws to memory (QT_QPA_PLATFORM=offscreen, set by the caller), or,
  with KBO_REAL_WINDOWS=1 for measurements, real windows are made and kept off-screen.
"""
import os
import sys

source, folder = sys.argv[1], sys.argv[2]
sys.path.insert(0, source)
sys.argv = ['keybard_host'] + sys.argv[3:]

from PySide6.QtCore import QPoint, QStandardPaths  # noqa: E402
import keybard_host.__main__ as main  # noqa: E402


class Paths:
    AppLocalDataLocation = QStandardPaths.AppLocalDataLocation

    @staticmethod
    def writableLocation(_location): return folder


main.QStandardPaths = Paths
# No boards, unless KBO_ONLY_SERIAL names the one test board it may open (read-only, as always).
only = os.environ.get('KBO_ONLY_SERIAL')
if only:
    found = main.candidates
    main.candidates = lambda hid: [d for d in found(hid) if d.get('serial_number') == only]
else:
    main.candidates = lambda hid: []
    main.hid_backend = lambda: None

if os.environ.get('KBO_REAL_WINDOWS'):
    FAR = -32000
    surface_init = main.Surface.__init__

    def init(self, port):
        surface_init(self, port)
        self.move(FAR, FAR)  # before it is first shown
        self.loadFinished.connect(lambda ok: print('[startup] overlay page loaded', flush=True))

    def place(self):
        self.size_surface()
        self.surface.move(FAR, FAR)

    main.Surface.__init__ = init
    main.Host.place = place
    main.Host.size_surface = lambda self, scale=None: None
    main.OverlayControls.anchor = lambda self: QPoint(FAR, FAR)

main.main()

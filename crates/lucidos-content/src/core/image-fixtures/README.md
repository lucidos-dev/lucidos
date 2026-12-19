# Image decoder fixtures

All fixtures are synthetic solid-colour images with no camera or personal metadata.

- `grid.heic`: 1150 × 1050 pixels, encoded with `sips -s format heic`. The file contains a HEIF `grid` item and `dimg` references to its tiles.
- `still.avif`: 6 × 4 pixels, encoded with `sips -s format avif`.
- `orientation-6.heic`: 40 × 24 raw pixels with EXIF orientation 6, encoded with macOS ImageIO. Its displayed dimensions are 24 × 40.

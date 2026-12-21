"""Play a local file, then print only the marks changed during this session."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile


def review(video):
    caps = json.loads(subprocess.check_output(["kinetty", "--capabilities"]))
    if caps["contract"] != 1 or "result-file" not in caps["features"]:
        raise SystemExit("This example needs session contract 1 with result files")
    with tempfile.TemporaryDirectory() as work:
        result = Path(work) / "result.json"
        manifest = Path(work) / "session.json"
        # The player refuses a manifest that other users can read.
        manifest.touch(mode=0o600)
        manifest.write_text(json.dumps({
            "contract": 1,
            "source": str(video.resolve(strict=True)),
            "result": str(result),
        }))
        subprocess.run(["kinetty", "--session", manifest], check=True)
        return json.loads(result.read_text()).get("marks", {})


if __name__ == "__main__":
    print(json.dumps(review(Path(sys.argv[1]))))

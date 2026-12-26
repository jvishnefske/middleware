"""CSP hash tokens for the inline <script> and <style> elements of a page.

    csp-hashes.py INDEX_HTML OUT_DIR

Writes OUT_DIR/script-src and OUT_DIR/style-src: one line each, the
space-separated `'sha256-<base64>'` tokens of every inline script (a
<script> with no src) and every <style> in INDEX_HTML, in document order.
A file is written empty when the page has none.

Why this exists: trunk emits the few lines that import and start the wasm
module as an inline <script type="module">, and the page's own <style> is
inline too. A Content-Security-Policy without 'unsafe-inline' has to allow
each by the SHA-256 of its exact text, which changes whenever the hashed
asset names in it do, so it is computed from the built page rather than
written down.

The text hashed is everything between the tags, byte for byte, which is
what a browser hashes. The page is tokenised with the standard library's
HTML parser rather than matched with regular expressions: script and style
contents are raw text that only the element's own end tag closes (whatever
whitespace or attributes follow its name), and markup quoted inside an HTML
comment is a comment, not an element.
"""

import base64
import hashlib
import pathlib
import sys
from html.parser import HTMLParser


def token(text: str) -> str:
    """The CSP source expression that allows exactly `text`."""
    digest = hashlib.sha256(text.encode("utf-8")).digest()
    return "'sha256-" + base64.b64encode(digest).decode("ascii") + "'"


class _InlineBlocks(HTMLParser):
    """Collects the text of every inline <script> and every <style>."""

    def __init__(self) -> None:
        super().__init__(convert_charrefs=False)
        self.scripts: list[str] = []
        self.styles: list[str] = []
        self._open: str | None = None
        self._inline = False
        self._text: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if tag in ("script", "style") and self._open is None:
            self._open = tag
            self._inline = tag == "style" or all(name != "src" for name, _ in attrs)
            self._text = []

    def handle_data(self, data: str) -> None:
        if self._open is not None:
            self._text.append(data)

    def handle_endtag(self, tag: str) -> None:
        if tag != self._open:
            return
        if self._inline:
            (self.scripts if tag == "script" else self.styles).append(
                "".join(self._text)
            )
        self._open = None


def _blocks(html: str) -> _InlineBlocks:
    parser = _InlineBlocks()
    parser.feed(html)
    parser.close()
    return parser


def inline_scripts(html: str) -> list[str]:
    """The text of every <script> that has no src attribute."""
    return _blocks(html).scripts


def inline_styles(html: str) -> list[str]:
    """The text of every <style> element."""
    return _blocks(html).styles


def _safe_path(raw: str) -> pathlib.Path:
    """Resolve `raw` and require it to lie inside CWD or `/nix/store`."""
    resolved = pathlib.Path(raw).resolve()
    cwd = pathlib.Path.cwd().resolve()
    if resolved.is_relative_to(cwd):
        return resolved
    nix_store = pathlib.Path("/nix/store").resolve()
    if resolved != nix_store and resolved.is_relative_to(nix_store):
        return resolved
    raise ValueError(f"path outside allowed directories: {raw}")


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        index_html = _safe_path(argv[1])
        out = _safe_path(argv[2])
    except ValueError as err:
        print(err, file=sys.stderr)
        return 2
    html = index_html.read_text(encoding="utf-8")
    out.mkdir(parents=True, exist_ok=True)
    (out / "script-src").write_text(" ".join(map(token, inline_scripts(html))) + "\n")
    (out / "style-src").write_text(" ".join(map(token, inline_styles(html))) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))

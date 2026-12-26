/** Small inline SF-Symbols-like glyphs (decorative, hidden from screen readers). */

export function SearchGlyph() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true" focusable="false">
      <circle cx="6.8" cy="6.8" r="5" fill="none" stroke="currentColor" strokeWidth="1.8" />
      <path d="M10.6 10.6 14.5 14.5" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
    </svg>
  );
}

export function FolderGlyph() {
  return (
    <svg width="20" height="20" viewBox="0 0 20 20" aria-hidden="true" focusable="false">
      <path
        d="M2 5.5A1.5 1.5 0 0 1 3.5 4h4l1.6 1.8h7.4A1.5 1.5 0 0 1 18 7.3v7.2a1.5 1.5 0 0 1-1.5 1.5h-13A1.5 1.5 0 0 1 2 14.5z"
        fill="#2f9bfa"
      />
      <path d="M2 7.5h16v7a1.5 1.5 0 0 1-1.5 1.5h-13A1.5 1.5 0 0 1 2 14.5z" fill="#5ab8ff" />
    </svg>
  );
}

export function FileGlyph() {
  return (
    <svg width="20" height="20" viewBox="0 0 20 20" aria-hidden="true" focusable="false">
      <path
        d="M5 2h6.5L16 6.5V17a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1z"
        fill="#e9e9ee"
        stroke="#b8b8c2"
        strokeWidth="0.8"
      />
      <path d="M11.5 2v4.5H16" fill="none" stroke="#b8b8c2" strokeWidth="0.8" />
    </svg>
  );
}

export interface RecentFolder {
  path: string;
  open_count: number;
  last_opened_at: string;
}

export interface RecentRequest {
  target: { kind: "dialog"; hwnd: number } | { kind: "explorer" };
  folders: RecentFolder[];
}

export function filterFolders(folders: RecentFolder[], query: string): RecentFolder[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return folders;
  return folders.filter((folder) => folder.path.toLowerCase().includes(needle));
}

export interface SearchResult {
  id: number;
  kind: string;
  name: string;
  path: string;
  score: number;
}

export const SEARCH_RESULT_LIMIT = 50;

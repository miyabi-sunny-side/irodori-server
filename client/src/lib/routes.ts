export interface RouteMatch {
  index: number;
  params: Record<string, string>;
}

interface RouteDef {
  pattern: RegExp;
  params: string[];
  title: string;
  path: string;
}

// Index order matches pages rendered by App.svelte:
// 0: Workbench (/), 1: Scripts (/scripts), 2: Voices (/voices),
// 3: Dictionary (/dictionary), 4: History (/history), 5: Settings (/settings)
export const routes: RouteDef[] = [
  { pattern: /^\/$/, params: [], title: "試聴・比較", path: "/" },
  { pattern: /^\/scripts$/, params: [], title: "台本", path: "/scripts" },
  {
    pattern: /^\/(voices|references)$/,
    params: [],
    title: "話者・声",
    path: "/voices",
  },
  {
    pattern: /^\/dictionary$/,
    params: [],
    title: "読み辞書",
    path: "/dictionary",
  },
  { pattern: /^\/history$/, params: [], title: "履歴", path: "/history" },
  {
    pattern: /^\/(settings|credits)$/,
    params: [],
    title: "設定・クレジット",
    path: "/settings",
  },
];

export function matchRoute(pathname: string): RouteMatch {
  for (const [index, route] of routes.entries()) {
    const found = pathname.match(route.pattern);
    if (found) {
      const params: Record<string, string> = {};
      route.params.forEach((name, position) => {
        params[name] = decodeURIComponent(found[position + 1]);
      });
      return { index, params };
    }
  }
  return { index: 0, params: {} };
}

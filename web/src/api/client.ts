import { getCsrf, setCsrf } from "./csrf";

export class ApiError extends Error {
  constructor(public status: number, public code: string | null, message: string) {
    super(message);
    this.name = "ApiError";
  }
}

export interface RequestOpts {
  method?: string;
  body?: unknown;
  csrf?: boolean;
}

async function parseError(res: Response): Promise<ApiError> {
  let code: string | null = null;
  let message = `HTTP ${res.status}`;
  try {
    const body = await res.json();
    if (body && typeof body.error === "string") { code = body.error; message = body.error; }
  } catch { /* no JSON body */ }
  return new ApiError(res.status, code, message);
}

function buildInit(opts: RequestOpts): RequestInit {
  const headers: Record<string, string> = {};
  const init: RequestInit = { method: opts.method ?? "GET", credentials: "same-origin", headers };
  if (opts.body !== undefined) {
    headers["content-type"] = "application/json";
    init.body = JSON.stringify(opts.body);
  }
  if (opts.csrf) {
    const t = getCsrf();
    if (t) headers["x-csrf-token"] = t;
  }
  return init;
}

async function readOk<T>(res: Response): Promise<T> {
  if (res.status === 204) return undefined as T;
  return (await res.json()) as T;
}

export async function request<T>(path: string, opts: RequestOpts = {}): Promise<T> {
  let res = await fetch(path, buildInit(opts));
  if (res.ok) return readOk<T>(res);

  // One-shot CSRF recovery for unsafe methods.
  if (res.status === 403 && opts.csrf) {
    const err = await parseError(res);
    if (err.code === "csrf") {
      const refreshed = await fetch("/auth/csrf", { credentials: "same-origin" });
      if (refreshed.ok) {
        const body = (await refreshed.json()) as { csrf_token?: string };
        if (body.csrf_token) setCsrf(body.csrf_token);
        res = await fetch(path, buildInit(opts));
        if (res.ok) return readOk<T>(res);
      }
    }
    throw err.status === res.status ? err : await parseError(res);
  }

  throw await parseError(res);
}

import { request } from "./client";
import { setCsrf } from "./csrf";

export interface SetupResp { otpauth_url: string; secret_base32: string; }
export interface LoginResp { username: string; role: string; csrf_token: string; }
export interface Me { username: string; role: string; }

export function setup(username: string, password: string): Promise<SetupResp> {
  return request<SetupResp>("/auth/setup", { method: "POST", body: { username, password } });
}

export function confirmMfa(username: string, password: string, code: string): Promise<void> {
  return request<void>("/auth/mfa/confirm", { method: "POST", body: { username, password, code } });
}

export async function login(req: { username: string; password: string; code: string }): Promise<LoginResp> {
  const r = await request<LoginResp>("/auth/login", { method: "POST", body: req });
  setCsrf(r.csrf_token);
  return r;
}

export function logout(): Promise<void> {
  return request<void>("/auth/logout", { method: "POST", csrf: true });
}

export function me(): Promise<Me> {
  return request<Me>("/auth/me");
}

export async function fetchCsrf(): Promise<string> {
  const r = await request<{ csrf_token: string }>("/auth/csrf");
  setCsrf(r.csrf_token);
  return r.csrf_token;
}

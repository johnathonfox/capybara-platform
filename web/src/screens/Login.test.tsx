import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router-dom";
import { Login } from "./Login";
import { AuthProvider } from "../auth/AuthContext";
import * as authApi from "../api/auth";
import { ApiError } from "../api/client";

function renderLogin() {
  vi.spyOn(authApi, "me").mockRejectedValue(new ApiError(401, null, "no session"));
  vi.spyOn(authApi, "fetchCsrf").mockResolvedValue("TOK");
  return render(
    <AuthProvider>
      <MemoryRouter><Login /></MemoryRouter>
    </AuthProvider>
  );
}

async function fill() {
  await userEvent.type(screen.getByLabelText(/username/i), "admin");
  await userEvent.type(screen.getByLabelText(/password/i), "pw");
  await userEvent.type(screen.getByLabelText(/code/i), "123456");
  await userEvent.click(screen.getByRole("button", { name: /sign in/i }));
}

describe("Login", () => {
  beforeEach(() => vi.restoreAllMocks());

  it("calls login with the entered credentials", async () => {
    const spy = vi.spyOn(authApi, "login").mockResolvedValue({ username: "admin", role: "admin", csrf_token: "t" });
    renderLogin();
    await fill();
    expect(spy).toHaveBeenCalledWith({ username: "admin", password: "pw", code: "123456" });
  });

  it("shows a mapped error on 401", async () => {
    vi.spyOn(authApi, "login").mockRejectedValue(new ApiError(401, "invalid credentials", "invalid credentials"));
    renderLogin();
    await fill();
    expect(await screen.findByText(/invalid credentials or code/i)).toBeInTheDocument();
  });
});

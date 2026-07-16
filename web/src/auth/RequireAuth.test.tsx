import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter, Routes, Route } from "react-router-dom";
import { AuthProvider } from "./AuthContext";
import { RequireAuth } from "./RequireAuth";
import * as authApi from "../api/auth";
import { ApiError } from "../api/client";

function tree() {
  return (
    <AuthProvider>
      <MemoryRouter initialEntries={["/"]}>
        <Routes>
          <Route path="/login" element={<div>LOGIN PAGE</div>} />
          <Route path="/" element={<RequireAuth><div>DASHBOARD</div></RequireAuth>} />
        </Routes>
      </MemoryRouter>
    </AuthProvider>
  );
}

describe("RequireAuth", () => {
  beforeEach(() => vi.restoreAllMocks());

  it("renders children when /auth/me succeeds", async () => {
    vi.spyOn(authApi, "me").mockResolvedValue({ username: "a", role: "admin" });
    vi.spyOn(authApi, "fetchCsrf").mockResolvedValue("TOK");
    render(tree());
    await waitFor(() => expect(screen.getByText("DASHBOARD")).toBeInTheDocument());
  });

  it("redirects to /login when /auth/me is 401", async () => {
    vi.spyOn(authApi, "me").mockRejectedValue(new ApiError(401, "invalid credentials", "invalid credentials"));
    vi.spyOn(authApi, "fetchCsrf").mockResolvedValue("TOK");
    render(tree());
    await waitFor(() => expect(screen.getByText("LOGIN PAGE")).toBeInTheDocument());
  });
});

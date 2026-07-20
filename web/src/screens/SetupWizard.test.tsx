import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router-dom";
import { SetupWizard } from "./SetupWizard";
import * as authApi from "../api/auth";
import { ApiError } from "../api/client";

function renderSetup() {
  return render(<MemoryRouter><SetupWizard /></MemoryRouter>);
}

describe("SetupWizard", () => {
  beforeEach(() => vi.restoreAllMocks());

  it("shows the secret after setup, then confirms the code", async () => {
    vi.spyOn(authApi, "setup").mockResolvedValue({ otpauth_url: "otpauth://totp/x", secret_base32: "JBSWY3DP" });
    const confirm = vi.spyOn(authApi, "confirmMfa").mockResolvedValue(undefined);
    renderSetup();
    await userEvent.type(screen.getByLabelText(/username/i), "admin");
    await userEvent.type(screen.getByLabelText(/password/i), "pw");
    await userEvent.click(screen.getByRole("button", { name: /create account/i }));
    expect(await screen.findByText(/JBSWY3DP/)).toBeInTheDocument();
    await userEvent.type(screen.getByLabelText(/code/i), "123456");
    await userEvent.click(screen.getByRole("button", { name: /confirm/i }));
    expect(confirm).toHaveBeenCalledWith("admin", "pw", "123456");
  });

  it("maps a 409 to already-initialized", async () => {
    vi.spyOn(authApi, "setup").mockRejectedValue(new ApiError(409, "already initialized", "already initialized"));
    renderSetup();
    await userEvent.type(screen.getByLabelText(/username/i), "admin");
    await userEvent.type(screen.getByLabelText(/password/i), "pw");
    await userEvent.click(screen.getByRole("button", { name: /create account/i }));
    expect(await screen.findByText(/already initialized/i)).toBeInTheDocument();
  });
});

import { describe, it, expect, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { OrderTicket } from "./OrderTicket";

describe("OrderTicket", () => {
  it("builds a market qty order with strings and no notional", async () => {
    const onSubmit = vi.fn();
    render(<OrderTicket onSubmit={onSubmit} busy={false} />);
    await userEvent.type(screen.getByLabelText(/quantity/i), "10");
    await userEvent.click(screen.getByRole("button", { name: /place order/i }));
    expect(onSubmit).toHaveBeenCalledTimes(1);
    const req = onSubmit.mock.calls[0][0];
    expect(req).toMatchObject({
      instrument_id: "AAPL.US", side: "buy", order_type: "market", qty: "10", time_in_force: "day",
    });
    expect(req.notional).toBeUndefined();
    expect(typeof req.qty).toBe("string");
  });

  it("omits qty and sends notional when sizing by notional", async () => {
    const onSubmit = vi.fn();
    render(<OrderTicket onSubmit={onSubmit} busy={false} />);
    await userEvent.click(screen.getByLabelText(/notional/i)); // toggle to notional sizing
    await userEvent.type(screen.getByLabelText(/amount/i), "500");
    await userEvent.click(screen.getByRole("button", { name: /place order/i }));
    const req = onSubmit.mock.calls[0][0];
    expect(req.notional).toBe("500");
    expect(req.qty).toBeUndefined();
  });
});

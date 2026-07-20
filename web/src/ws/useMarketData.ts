import { useEffect, useRef, useState } from "react";
import { GatewayClient, type Status } from "./GatewayClient";
import { emptyState, reduce } from "./reducer";
import type { MarketState } from "../types";
import { INSTRUMENTS } from "../constants";

export function useMarketData(enabled: boolean): { state: MarketState; status: Status } {
  const [state, setState] = useState<MarketState>(emptyState);
  const [status, setStatus] = useState<Status>("closed");
  const stateRef = useRef<MarketState>(emptyState);

  useEffect(() => {
    if (!enabled) return;
    stateRef.current = emptyState;
    setState(emptyState);
    const client = new GatewayClient({
      url: "/ws",
      instruments: [...INSTRUMENTS],
      onMessage: (m) => {
        stateRef.current = reduce(stateRef.current, m);
        setState(stateRef.current);
      },
      onStatus: setStatus,
    });
    client.start();
    return () => client.stop();
  }, [enabled]);

  return { state, status };
}

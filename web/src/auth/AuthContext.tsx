import React, { createContext, useContext, useEffect, useState } from "react";
import { me as apiMe, logout as apiLogout, fetchCsrf, type Me } from "../api/auth";

interface AuthCtx {
  user: Me | null;
  loading: boolean;
  setUser: (u: Me | null) => void;
  signOut: () => Promise<void>;
}

const Ctx = createContext<AuthCtx | null>(null);

export function AuthProvider({ children }: { children: React.ReactNode }) {
  const [user, setUser] = useState<Me | null>(null);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    let active = true;
    (async () => {
      try {
        const m = await apiMe();
        await fetchCsrf().catch(() => undefined);
        if (active) setUser(m);
      } catch {
        if (active) setUser(null);
      } finally {
        if (active) setLoading(false);
      }
    })();
    return () => { active = false; };
  }, []);

  async function signOut() {
    try { await apiLogout(); } catch { /* ignore */ }
    setUser(null);
  }

  return <Ctx.Provider value={{ user, loading, setUser, signOut }}>{children}</Ctx.Provider>;
}

export function useAuth(): AuthCtx {
  const c = useContext(Ctx);
  if (!c) throw new Error("useAuth outside AuthProvider");
  return c;
}

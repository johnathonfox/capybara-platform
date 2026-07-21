import { Routes, Route } from "react-router-dom";
import { Login } from "./screens/Login";
import { SetupWizard } from "./screens/SetupWizard";
import { Dashboard } from "./screens/Dashboard";
import { StrategyFactory } from "./screens/StrategyFactory";
import { StrategyDetail } from "./screens/StrategyDetail";
import { RequireAuth } from "./auth/RequireAuth";

export function App() {
  return (
    <Routes>
      <Route path="/setup" element={<SetupWizard />} />
      <Route path="/login" element={<Login />} />
      <Route path="/" element={<RequireAuth><Dashboard /></RequireAuth>} />
      <Route path="/factory" element={<RequireAuth><StrategyFactory /></RequireAuth>} />
      <Route path="/factory/:id" element={<RequireAuth><StrategyDetail /></RequireAuth>} />
    </Routes>
  );
}

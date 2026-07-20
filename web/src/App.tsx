import { Routes, Route } from "react-router-dom";
import { Login } from "./screens/Login";
import { SetupWizard } from "./screens/SetupWizard";
import { Dashboard } from "./screens/Dashboard";
import { RequireAuth } from "./auth/RequireAuth";

export function App() {
  return (
    <Routes>
      <Route path="/setup" element={<SetupWizard />} />
      <Route path="/login" element={<Login />} />
      <Route path="/" element={<RequireAuth><Dashboard /></RequireAuth>} />
    </Routes>
  );
}

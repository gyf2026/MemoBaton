import "./locale";
import { createRoot } from "react-dom/client";
import "../../shared/ui/base.css";
import { App } from "./App";
import "./mobile.css";
import "./index.css";

createRoot(document.getElementById("root")!).render(<App />);

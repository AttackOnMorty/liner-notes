import React from "react";
import ReactDOM from "react-dom/client";
import "./styles/globals.css";
import "./styles/fonts.css";
import "./styles/app.css";
import { InkProvider } from "@/lib/ink/react";
import { TooltipProvider } from "@/components/ui/tooltip";
import { App } from "./App";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <InkProvider>
      <TooltipProvider delayDuration={300}>
        <App />
      </TooltipProvider>
    </InkProvider>
  </React.StrictMode>
);

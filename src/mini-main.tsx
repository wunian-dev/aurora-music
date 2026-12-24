import React from "react";
import ReactDOM from "react-dom/client";
import { MiniBar } from "./MiniBar";
import "./styles/index.css";

ReactDOM.createRoot(document.getElementById("mini-root") as HTMLElement).render(
  <React.StrictMode>
    <MiniBar />
  </React.StrictMode>
);

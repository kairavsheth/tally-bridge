import { render } from "preact";
import { App } from "./app";
import { DialogProvider } from "./components/dialogs";
import "./style.css";

render(
  <DialogProvider>
    <App />
  </DialogProvider>,
  document.getElementById("root")!
);

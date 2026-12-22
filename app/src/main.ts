import { mount } from "svelte";
import "./app.css";
import App from "./App.svelte";
import Viewer from "./Viewer.svelte";

// The viewer window is the same bundle, opened as index.html?viewer.
export default mount(location.search === "?viewer" ? Viewer : App, { target: document.getElementById("app")! });

import { render } from "solid-js/web";
import { BoardApp } from "./board";
import "./style.css";

render(() => <BoardApp />, document.getElementById("app")!);

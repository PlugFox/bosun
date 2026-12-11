import { render } from "solid-js/web";
import { BoardApp } from "./board";
import "./style.css";
import "./kanban.css";

render(() => <BoardApp />, document.getElementById("app")!);

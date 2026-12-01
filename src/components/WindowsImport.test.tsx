import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { WindowsImport } from "./WindowsImport";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

it("applies a Windows import only after the exact folder review is confirmed", async () => {
  vi.mocked(open)
    .mockResolvedValueOnce("/Volumes/Transfer/Backup")
    .mockResolvedValueOnce("/Users/test/Projects/Cotton");
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === "windows_import_inspect")
      return {
        projects: [
          {
            id: "cotton",
            name: "Cotton",
            windowsPath: "D:\\Sources\\Cotton",
            drive: true,
            history: 2,
          },
        ],
        archivedRegistrations: 0,
        driveFiles: 1,
      };
    if (command === "windows_import_review")
      return {
        projects: [
          {
            id: "cotton",
            name: "Cotton",
            macPath: "/Users/test/Projects/Cotton",
            unchanged: 1,
            changed: ["Notes.md"],
            unverified: [],
            missing: [],
            extra: 0,
          },
        ],
        snapshots: 1,
        driveFiles: 1,
        token: "confirmed-plan",
      };
  });
  const user = userEvent.setup();
  render(<WindowsImport />);
  await user.click(
    screen.getByRole("button", { name: "Start Windows import" }),
  );
  await user.click(
    screen.getByRole("button", { name: "Choose Windows backup folder" }),
  );
  expect(
    await screen.findByRole("button", { name: "Review import" }),
  ).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "Choose Mac folder" }));
  await user.click(screen.getByRole("button", { name: "Review import" }));
  expect(
    await screen.findByText(/1 verified matches · 1 changed/),
  ).toBeInTheDocument();
  expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toEqual([
    "windows_import_inspect",
    "windows_import_review",
  ]);
  await user.click(
    screen.getByRole("button", { name: "Import reviewed workspace" }),
  );
  expect(await screen.findByRole("status")).toHaveTextContent(
    "Workspace imported. Drive is paused.",
  );
  expect(invoke).toHaveBeenLastCalledWith("windows_import_apply", {
    request: {
      backup: "/Volumes/Transfer/Backup",
      roots: { cotton: "/Users/test/Projects/Cotton" },
    },
    token: "confirmed-plan",
  });
});

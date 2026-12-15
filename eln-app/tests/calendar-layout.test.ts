import assert from "node:assert/strict";
import test from "node:test";
import { buildCalendarWeek } from "../src/calendarLayout.ts";
import type { Experiment, Task } from "../src/domain.ts";

const monday = new Date("2026-12-14T00:00:00");
const experiment: Experiment = {
  id: "visible",
  title: "Visible",
  code: "V",
  description: "",
  color: "#6957e8",
};
const task = (
  id: string,
  start: string,
  end: string,
  experimentId = experiment.id,
): Task => ({ id, title: id, start, end, experimentId, status: "planned" });

test("an empty week retains all seven day headers without busy hours", () => {
  const { days, busyRanges } = buildCalendarWeek(monday, [], []);
  assert.deepEqual(
    days.map(({ date }) => date.getDate()),
    [14, 15, 16, 17, 18, 19, 20],
  );
  assert.ok(days.every(({ entries }) => entries.length === 0));
  assert.deepEqual(busyRanges, []);
});

test("hidden, unassigned and out-of-week tasks do not affect focus", () => {
  const hidden = { ...experiment, id: "hidden", hidden: true };
  const { days, busyRanges } = buildCalendarWeek(
    monday,
    [
      task("a", "2026-12-14T02:00", "2026-12-14T05:00", hidden.id),
      task("b", "2026-12-15T03:00", "2026-12-15T04:00", "missing"),
      task("c", "2026-12-13T21:00", "2026-12-14T00:00"),
      task("d", "2026-12-21T00:00", "2026-12-21T01:00"),
    ],
    [experiment, hidden],
  );
  assert.ok(days.every(({ entries }) => entries.length === 0));
  assert.deepEqual(busyRanges, []);
});

test("focus merges occupied hours across days but keeps gaps between runs", () => {
  const morning = task("a", "2026-12-14T09:30", "2026-12-14T11:00");
  const { days, busyRanges } = buildCalendarWeek(
    monday,
    [
      task("b", "2026-12-17T14:20", "2026-12-17T15:00:01"),
      task("c", "2026-12-16T10:15", "2026-12-16T10:45"),
      task("d", "2026-12-19T08:00", "2026-12-19T09:00"),
      morning,
      task("e", "2026-12-15T09:30", "2026-12-15T11:00"),
    ],
    [experiment],
  );
  assert.deepEqual(busyRanges, [
    { start: 8, end: 11 },
    { start: 14, end: 16 },
  ]);
  const entry = days[0].entries[0];
  assert.equal(entry.task.id, morning.id);
  assert.equal(entry.experiment.id, experiment.id);
  assert.equal(entry.startHour, 9.5);
  assert.equal(entry.endHour, 11);
  assert.ok(Math.abs(days[3].entries[0].endHour - (15 + 1 / 3600)) < 1e-9);
});

test("overnight tasks split at local midnight and clip to the selected week", () => {
  const { days, busyRanges } = buildCalendarWeek(
    monday,
    [
      task("a", "2026-12-13T21:30", "2026-12-14T00:30"),
      task("b", "2026-12-15T23:30", "2026-12-16T01:15"),
      task("c", "2026-12-17T22:45", "2026-12-18T00:00"),
      task("d", "2026-12-20T23:00", "2026-12-21T03:30"),
    ],
    [experiment],
  );
  assert.deepEqual(
    days.map(({ entries }) =>
      entries.map(({ task, startHour, endHour }) => [
        task.id,
        startHour,
        endHour,
      ]),
    ),
    [
      [["a", 0, 0.5]],
      [["b", 23.5, 24]],
      [["b", 0, 1.25]],
      [["c", 22.75, 24]],
      [],
      [],
      [["d", 23, 24]],
    ],
  );
  assert.deepEqual(busyRanges, [
    { start: 0, end: 2 },
    { start: 22, end: 24 },
  ]);
});

test("an intervening full day makes all 24 hours visible", () => {
  const { days, busyRanges } = buildCalendarWeek(
    monday,
    [task("long", "2026-12-14T20:00", "2026-12-16T06:00")],
    [experiment],
  );
  assert.equal(days[1].entries[0].startHour, 0);
  assert.equal(days[1].entries[0].endHour, 24);
  assert.deepEqual(busyRanges, [{ start: 0, end: 24 }]);
});

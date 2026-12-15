import { isExperimentVisible, type Experiment, type Task } from "./domain";

export function addDays(date: Date, count: number) {
  const result = new Date(date);
  result.setDate(result.getDate() + count);
  return result;
}

export interface CalendarEntry {
  task: Task;
  experiment: Experiment;
  startHour: number;
  endHour: number;
}

// Keep the wall-clock grid aligned across days, including daylight-saving changes.
function clockHour(date: Date) {
  return date.getHours() + date.getMinutes() / 60 + date.getSeconds() / 3600;
}

export function buildCalendarWeek(
  week: Date,
  tasks: Task[],
  experiments: Experiment[],
) {
  const visible = new Map(
    experiments.filter(isExperimentVisible).map((item) => [item.id, item]),
  );
  const days = Array.from({ length: 7 }, (_, i) => ({
    date: addDays(week, i),
    entries: [] as CalendarEntry[],
  }));
  const weekEnd = addDays(week, 7);
  const occupied = Array<boolean>(24).fill(false);

  for (const task of tasks) {
    const experiment = visible.get(task.experimentId);
    if (!experiment) continue;
    const start = new Date(task.start);
    const end = new Date(task.end);
    if (!(start < end && start < weekEnd && end > week)) continue;

    // Split at local midnight. An end exactly on the boundary belongs only
    // to the preceding day, and every segment still opens the original Task.
    days.forEach(({ date, entries }, index) => {
      const next = days[index + 1]?.date ?? weekEnd;
      if (start >= next || end <= date) return;
      const startHour = start <= date ? 0 : clockHour(start);
      const endHour = end >= next ? 24 : clockHour(end);
      entries.push({ task, experiment, startHour, endHour });
      occupied.fill(true, Math.floor(startHour), Math.ceil(endHour));
    });
  }

  // Use the union of occupied hours so each row has one time across all days.
  const busyRanges: { start: number; end: number }[] = [];
  occupied.forEach((busy, hour) => {
    if (!busy) return;
    const last = busyRanges.at(-1);
    if (last?.end === hour) last.end++;
    else busyRanges.push({ start: hour, end: hour + 1 });
  });
  return { days, busyRanges };
}

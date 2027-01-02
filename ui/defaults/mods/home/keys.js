// How the key of an issue reads beside those of other projects. Every function here is pure.

export const lastPart = (project) => project.split("/").at(-1);

// The projects of the issues, each with its short name, or with its owner too when two share one.
export function projectNames(issues) {
  const projects = [...new Set(issues.map(({ project }) => project))];
  const isShared = (name) => projects.filter((project) => lastPart(project) === name).length > 1;
  return new Map(projects.map((project) => [project, isShared(lastPart(project)) ? project : lastPart(project)]));
}

// Returns how to write the key of an issue: after its project, unless `names` has that project alone.
export function keyWriter(names) {
  return ({ project, issue }) => {
    if (names.size === 1 && names.has(project)) return issue;
    const name = names.get(project) ?? lastPart(project);
    return issue.startsWith("#") ? `${name}${issue}` : `${name} ${issue}`;
  };
}

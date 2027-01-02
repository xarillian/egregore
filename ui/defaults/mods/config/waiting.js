// Which conditions of an issue ask the operator for something. The Home page and the page of an issue use it too.

// Whether nobody has to act on a condition. The operator paused the issue, so it does not ask them for anything.
export const isQuiet = ({ name }) => name === "paused_by_operator";

export const isWaitingForOperator = (condition) => condition.waits_on === "operator" && !isQuiet(condition);

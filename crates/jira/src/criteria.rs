//! What the listed issues are narrowed by, such as their type or priority.

use crate::client::{Choice, IssueList, IssueSummary, ParentIssue, jql_string};
use gpui::SharedString;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, btree_map},
};

const UNASSIGNED_ID: &str = "";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Criterion {
    Kind,
    Priority,
    Epic,
    Assignee,
}

impl Criterion {
    pub fn title(self) -> &'static str {
        match self {
            Self::Kind => "Type",
            Self::Priority => "Priority",
            Self::Epic => "Epic",
            Self::Assignee => "Assignee",
        }
    }

    fn choice(self, issue: &IssueSummary, issues: &[IssueSummary]) -> Option<Choice> {
        let named = |name: &SharedString| Choice {
            id: name.clone(),
            name: name.clone(),
        };
        match self {
            Self::Kind => Some(named(&issue.kind)),
            Self::Priority => issue.priority.as_ref().map(named),
            Self::Epic => epic(issue, issues).map(|epic| Choice {
                id: epic.key.clone(),
                name: epic.summary.clone(),
            }),
            Self::Assignee => Some(match &issue.assignee {
                Some(assignee) => Choice {
                    id: assignee.account_id.clone(),
                    name: assignee.name.clone(),
                },
                None => Choice {
                    id: UNASSIGNED_ID.into(),
                    name: "Unassigned".into(),
                },
            }),
        }
    }

    fn jql(self, chosen: &[Choice]) -> String {
        let field = match self {
            Self::Kind => "issuetype",
            Self::Priority => "priority",
            Self::Epic => "parent",
            Self::Assignee => "assignee",
        };
        let is_empty = |choice: &&Choice| self == Self::Assignee && choice.id == UNASSIGNED_ID;
        let values = chosen
            .iter()
            .filter(|choice| !is_empty(choice))
            .map(|choice| jql_string(&choice.id))
            .collect::<Vec<_>>()
            .join(", ");
        let has_empty = chosen.iter().any(|choice| is_empty(&choice));
        match (values.is_empty(), has_empty) {
            (true, _) => format!("{field} is EMPTY"),
            (false, false) => format!("{field} in ({values})"),
            (false, true) => format!("({field} in ({values}) OR {field} is EMPTY)"),
        }
    }
}

/// The parent of a subtask is not an epic, but the parent of that one can be. It is
/// only known when it is listed too.
fn epic<'a>(issue: &'a IssueSummary, issues: &'a [IssueSummary]) -> Option<&'a ParentIssue> {
    let parent = issue.parent.as_ref()?;
    if !issue.is_subtask {
        return Some(parent);
    }
    issues
        .iter()
        .find(|issue| issue.key == parent.key)
        .filter(|issue| !issue.is_subtask)?
        .parent
        .as_ref()
}

/// Issues have to match one choice of each criterion that has any.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Criteria {
    /// Never holds an empty list.
    chosen: BTreeMap<Criterion, Vec<Choice>>,
}

impl Criteria {
    pub fn is_empty(&self) -> bool {
        self.chosen.is_empty()
    }

    pub fn chosen(&self, criterion: Criterion) -> &[Choice] {
        self.chosen.get(&criterion).map_or(&[], Vec::as_slice)
    }

    pub fn is_chosen(&self, criterion: Criterion, id: &str) -> bool {
        self.chosen(criterion).iter().any(|choice| choice.id == id)
    }

    pub fn toggle(&mut self, criterion: Criterion, choice: Choice) {
        match self.chosen.entry(criterion) {
            btree_map::Entry::Vacant(entry) => {
                entry.insert(vec![choice]);
            }
            btree_map::Entry::Occupied(mut entry) => {
                let choices = entry.get_mut();
                let count = choices.len();
                choices.retain(|other| other.id != choice.id);
                if choices.len() == count {
                    choices.push(choice);
                } else if choices.is_empty() {
                    entry.remove();
                }
            }
        }
    }

    pub fn clear(&mut self, criterion: Criterion) {
        self.chosen.remove(&criterion);
    }

    /// `issues` is the whole list that the issue is from.
    pub fn matches(&self, issue: &IssueSummary, issues: &[IssueSummary]) -> bool {
        self.chosen.keys().all(|criterion| {
            criterion
                .choice(issue, issues)
                .is_some_and(|choice| self.is_chosen(*criterion, &choice.id))
        })
    }

    /// `None` when nothing is chosen.
    pub fn jql(&self) -> Option<String> {
        let conditions = self
            .chosen
            .iter()
            .map(|(criterion, chosen)| criterion.jql(chosen))
            .collect::<Vec<_>>();
        (!conditions.is_empty()).then(|| conditions.join(" AND "))
    }

    /// What can be chosen, with the number of listed issues that have it. `priorities`
    /// are all those of the site, the most important first.
    pub fn choices(
        &self,
        criterion: Criterion,
        list: Option<&IssueList>,
        priorities: &[SharedString],
    ) -> Vec<(Choice, usize)> {
        let mut choices: Vec<(Choice, usize)> = Vec::new();
        let mut add = |choice: Choice, count: usize| match choices
            .iter_mut()
            .find(|(other, _)| other.id == choice.id)
        {
            Some((_, total)) => *total += count,
            None => choices.push((choice, count)),
        };
        if let Some(list) = list {
            for issue in &list.issues {
                if let Some(choice) = criterion.choice(issue, &list.issues) {
                    add(choice, 1);
                }
            }
            // The issues that are not listed can have any of the others.
            if list.has_more && criterion == Criterion::Priority {
                for name in priorities {
                    add(
                        Choice {
                            id: name.clone(),
                            name: name.clone(),
                        },
                        0,
                    );
                }
            }
        }
        for choice in self.chosen(criterion) {
            add(choice.clone(), 0);
        }
        choices.sort_by_cached_key(|(choice, _)| {
            let rank = match criterion {
                Criterion::Priority => priorities
                    .iter()
                    .position(|name| *name == choice.name)
                    .unwrap_or(priorities.len()),
                _ => 0,
            };
            (
                Reverse(choice.id == UNASSIGNED_ID),
                rank,
                choice.name.to_lowercase(),
            )
        });
        choices
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{Status, StatusCategory, User};
    use time::OffsetDateTime;

    fn issue(key: &str, kind: &str, priority: &str, parent: Option<&str>) -> IssueSummary {
        IssueSummary {
            key: key.to_string().into(),
            summary: "Summary".into(),
            status: Status {
                name: "To Do".into(),
                category: StatusCategory::ToDo,
            },
            kind: kind.to_string().into(),
            is_subtask: kind == "Sub-task",
            parent: parent.map(|key| ParentIssue {
                key: key.to_string().into(),
                summary: format!("About {key}").into(),
            }),
            priority: Some(priority.to_string().into()),
            assignee: None,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn choice(id: &str) -> Choice {
        Choice {
            id: id.to_string().into(),
            name: id.to_string().into(),
        }
    }

    fn list() -> IssueList {
        let mut assigned = issue("SHOP-3", "Bug", "High", None);
        assigned.assignee = Some(User {
            account_id: "sam".into(),
            name: "Sam".into(),
            avatar_url: None,
        });
        IssueList {
            issues: vec![
                issue("SHOP-1", "Story", "Low", Some("SHOP-9")),
                issue("SHOP-2", "Sub-task", "High", Some("SHOP-1")),
                assigned,
                issue("SHOP-4", "Bug", "Low", Some("SHOP-8")),
            ],
            has_more: false,
        }
    }

    fn matching(criteria: &Criteria) -> Vec<String> {
        let list = list();
        list.issues
            .iter()
            .filter(|issue| criteria.matches(issue, &list.issues))
            .map(|issue| issue.key.to_string())
            .collect()
    }

    #[test]
    fn test_criteria_are_combined() {
        let mut criteria = Criteria::default();
        assert_eq!(matching(&criteria).len(), 4);
        assert_eq!(criteria.jql(), None);

        criteria.toggle(Criterion::Kind, choice("Bug"));
        criteria.toggle(Criterion::Kind, choice("Story"));
        assert_eq!(matching(&criteria), ["SHOP-1", "SHOP-3", "SHOP-4"]);
        criteria.toggle(Criterion::Priority, choice("Low"));
        assert_eq!(matching(&criteria), ["SHOP-1", "SHOP-4"]);
        assert_eq!(
            criteria.jql().as_deref(),
            Some(r#"issuetype in ("Bug", "Story") AND priority in ("Low")"#)
        );

        criteria.toggle(Criterion::Priority, choice("Low"));
        criteria.clear(Criterion::Kind);
        assert!(criteria.is_empty());
    }

    #[test]
    fn test_subtasks_belong_to_the_epic_of_their_parent() {
        let mut criteria = Criteria::default();
        criteria.toggle(Criterion::Epic, choice("SHOP-9"));
        assert_eq!(matching(&criteria), ["SHOP-1", "SHOP-2"]);
        let names: Vec<_> = criteria
            .choices(Criterion::Epic, Some(&list()), &[])
            .into_iter()
            .map(|(choice, count)| (choice.name.to_string(), count))
            .collect();
        assert_eq!(
            names,
            [
                ("About SHOP-8".to_string(), 1),
                ("About SHOP-9".to_string(), 2)
            ]
        );
    }

    #[test]
    fn test_unassigned_issues_can_be_chosen() {
        let mut criteria = Criteria::default();
        criteria.toggle(Criterion::Assignee, choice(UNASSIGNED_ID));
        assert_eq!(matching(&criteria), ["SHOP-1", "SHOP-2", "SHOP-4"]);
        assert_eq!(criteria.jql().as_deref(), Some("assignee is EMPTY"));
        criteria.toggle(Criterion::Assignee, choice("sam"));
        assert_eq!(matching(&criteria).len(), 4);
        assert_eq!(
            criteria.jql().as_deref(),
            Some(r#"(assignee in ("sam") OR assignee is EMPTY)"#)
        );
    }

    #[test]
    fn test_choices_follow_the_order_of_priorities() {
        let priorities = ["Highest", "High", "Low"].map(SharedString::from);
        let names = |criteria: &Criteria, list: &IssueList| {
            criteria
                .choices(Criterion::Priority, Some(list), &priorities)
                .into_iter()
                .map(|(choice, count)| format!("{} {count}", choice.name))
                .collect::<Vec<_>>()
        };
        let mut list = list();
        let mut criteria = Criteria::default();
        assert_eq!(names(&criteria, &list), ["High 2", "Low 2"]);
        criteria.toggle(Criterion::Priority, choice("Blocker"));
        assert_eq!(names(&criteria, &list), ["High 2", "Low 2", "Blocker 0"]);
        list.has_more = true;
        assert_eq!(
            names(&criteria, &list),
            ["Highest 0", "High 2", "Low 2", "Blocker 0"]
        );
    }
}

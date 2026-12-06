# Mr. Lister

The shared language for personal lists and agent collaboration.

## Language

**Profile**:
An isolated collection of **Spaces**, agent grants, and settings.
_Avoid_: Account, workspace

**Space**:
A collection of **Lists** and **Context Entries** sharing one access boundary.
_Avoid_: Project, folder

**List**:
A named collection of **Items** with **Fields**, **Views**, and a default **Kind**.

**Item**:
An independently editable entry in a **List**, with a title, values, and notes.
_Avoid_: Record, task (unless the list specifically contains tasks)

**Kind**:
The default presentation of a **List**: checklist, table, kanban, or cards.

**Field**:
A named, typed value available on the **Items** in a **List**.

**View**:
A saved presentation of a **List**, including filtering, ordering, and grouping.

**Context Entry**:
A named piece of shared agent memory belonging to a **Space**.

**Agent**:
A named, paired software actor with access limited by its **Grants**.

**Grant**:
Permission for an **Agent** to access one **Space** at a read, propose, or write level.
_Avoid_: Role, global permission

**Read**:
A **Grant** level allowing observation of the granted **Space**, never mutation.

**Propose**:
A **Grant** level allowing reads and submission of **Proposals**, not direct changes.

**Write**:
A **Grant** level allowing direct changes subject to required deletion confirmation.

**Actor**:
The person or **Agent** responsible for a logical change.

**Batch**:
A group of changes attributed to one logical operation and one **Actor**.

**Commit**:
An attributed historical version recording a logical change in one **Space**.

**Proposal**:
A change submitted by an **Agent** for human acceptance or rejection.

**Activity Feed**:
The chronological history of attributed **Batches** and changes.
_Avoid_: Git log (in product copy)

**Filter**:
An expression selecting **Items** by their values.

**Backups and Devices**:
The optional encrypted transfer of selected **Spaces** between machines.
_Avoid_: Push, pull, remote (in product copy)

**Ephemeral Profile**:
A **Profile** whose readable data exists only while unlocked.

**Corporate Profile**:
An **Ephemeral Profile** whose continued access depends on a renewable authority lease.

**mrlstr**:
The single machine-facing identifier for Mr. Lister: the MCP server id, the crate and binary prefix, the skill name, and the GitHub org. Product copy says Mr. Lister; agents and config say mrlstr.
_Avoid_: mr-lister, lister, MrLister

**Task Board**:
A **List** whose **Items** are tasks with an owner, a status, and a blocked-by relation, used by people and **Agents** to share work.
_Avoid_: Queue, swarm, backlog (in product copy)

**Claim**:
A **Write** that sets the owner of an unowned task **Item** and fails if an owner is already set, so concurrent **Agents** cannot take the same task.
_Avoid_: Assign (when the actor takes the task for itself)

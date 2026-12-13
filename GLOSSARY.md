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
A completable List lets its Items have a completion state; Checklist Lists are always completable.

**Item**:
An independently editable entry in a **List**, with a title, values, and notes.
_Avoid_: Record, task (unless the list specifically contains tasks)

**Kind**:
The default presentation of a **List**: checklist, table, kanban, or cards.

**Field**:
A named, typed value available on the **Items** in a **List**.

**Secret Field**:
A **Field** whose values are kept encrypted inside the **Space**'s own files, so they stay private even in history, and are hidden from **Agents** unless they hold **Reveal**.

**View**:
A saved presentation of a **List**: a named **Filter**, **Sort**, optional **Group**, and layout **Kind**, kept in the **List**'s own files.

**List Template**:
A named preset of **Kind**, **Fields**, **Views**, and optional **Commit Template** used to create a new **List**.

**Context Entry**:
A named piece of shared agent memory belonging to a **Space**. Versioned like **Items**, readable by every **Agent** with **Read** on the **Space**, and may expire after a time limit the writer sets.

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

**Reveal**:
Permission for an **Agent** to read the plaintext of **Secret Fields** in one **Space**. Separate from **Read**, **Propose**, and **Write**; never implied by them.

**Pairing Request**:
An **Agent**'s pending ask to be paired with a **Profile**. A human approves or denies it; an unanswered request expires, and an approved one is completed with a **Pairing Code**.

**Pairing Code**:
The six digits a human gives an **Agent** to complete an approved **Pairing Request**. Shown only in the app, only after approval.

**Agent Token**:
The secret an **Agent** presents to act under its **Grants**. Shown once at pairing, revocable at any time.
_Avoid_: Session

**Paused**:
A **Profile** state in which every **Agent** call is refused until a human resumes it.

**Audit Event**:
A recorded denial or security-relevant action involving an **Agent**. Never contains **Item** content.

**Actor**:
The person or **Agent** responsible for a logical change.

**Batch**:
A group of changes attributed to one logical operation and one **Actor**.

**Commit**:
An attributed historical version recording a logical change in one **Space**.

**Commit Template**:
The pattern a **List** uses to phrase the subject line of the **Commits** made to it.

**Proposal**:
A change submitted by an **Agent** for human acceptance or rejection.

**Activity Feed**:
The chronological history of attributed **Batches** and changes.
_Avoid_: Git log (in product copy)

**Filter**:
An expression selecting **Items** by their values. Shared by **Views** and **Agent** queries.

**Sort**:
The order a query or **View** places **Items** in: up to a few **Fields** with a direction each, always made total by the **List**'s manual order and **Item** identity.

**Group**:
One **Field** whose values partition a query or **View** into labelled sections with counts, such as kanban columns. An **Item** without a value falls into the last group.

**Page**:
One bounded slice of a query's **Items**, with its **Group** counts, its **Index State**, and a **Cursor** when more follow.

**Cursor**:
An opaque continuation token that resumes a query at the next **Page**. Valid only for the query that produced it.
_Avoid_: Offset, page number

**Index State**:
What the index is showing for a **Space**: committed (the files at a known **Commit**, or an empty **Space** before its first **Commit**), dirty (uncommitted external edits on disk), or stale (an update failed and a rebuild is pending). A state to display, never an error.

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

**Keychain Reference**:
A **Field** value that points at a credential kept in the operating system's keychain instead of holding the credential itself. Credentials never live in a **Space**.

**Task Board**:
A **List** whose **Items** are tasks with an owner, a status, and a blocked-by relation, used by people and **Agents** to share work.
_Avoid_: Queue, swarm, backlog (in product copy)

**Claim**:
A **Write** that sets the owner of an unowned task **Item** and fails if an owner is already set, so concurrent **Agents** cannot take the same task.
_Avoid_: Assign (when the actor takes the task for itself)

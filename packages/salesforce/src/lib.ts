// A synchronous, typed client for the Salesforce REST API: records of any
// object, typed standard objects, queries, aggregates and search written from
// typed descriptions, collaboration (activities, notes, files, Chatter, email),
// process (approvals, flows, lead conversion, ownership), and reports,
// dashboards and metadata. Requests go to the org chosen when the package is
// installed (the `orgUrl` build setting); the access token is read from the
// SALESFORCE_ACCESS_TOKEN secret inside the package, is never an argument and
// is never returned.
//
// Every operation normalizes its input, checks the normalized values, and sends
// exactly those values. Facts a check needs that the caller does not supply (a
// record's owner and account) are read from Salesforce first, never taken from
// the caller; a record that does not exist is checked with "" for them, so a
// denial does not reveal whether it exists. Updates refuse `OwnerId` and the
// fields a record's account comes from, so an owner- or account-scoped rule
// cannot be bypassed by moving the record (`changeOwner` is the one checked way
// to reassign), and typed operations refuse `custom` fields their typed
// arguments own, so a check's facts are those of the request sent.
//
// Operations copy caller values (field lists, values, conditions) inline before
// their check, element by element: the compiler's check discipline refuses
// passing a caller's value to a helper that runs before `check()`, so these
// copies cannot be shared.

import { delete as httpDelete, download, get, patch, post, Response } from "submilli:http";
import { appendText, exists, read, remove, stat, writeText } from "submilli:fs";
import { check } from "submilli:security";
import { encodeComponent } from "submilli:url";
import { apiVersion, orgUrl } from "./config";
import { SalesforceError, validationError } from "./errors";
import { accessToken } from "./org";
import {
    ApiName,
    FieldValue,
    idAmong,
    normalizeId,
    optionalId,
    normalizeName,
    PageOptions,
    PageWindow,
    pageWindow,
    FieldWrite,
    prepareValues,
    refuseActivityLinks,
    refuseScopeChange,
    requireDateTime,
    requireText,
    sortedDistinct,
} from "./request";
import {
    AggregateOrder,
    AggregateSpec,
    buildAggregate,
    buildQuery,
    buildSearch,
    Condition,
    containsLiteral,
    GroupKey,
    Measure,
    OrderBy,
    PreparedCondition,
    QuerySpec,
    quote,
    SearchObject,
    SearchSpec,
} from "./soql";
import {
    Account,
    AccountFilters,
    accountFrom,
    AccountRecordFilters,
    Campaign,
    CampaignFilters,
    campaignFrom,
    CampaignMember,
    CampaignMemberFilters,
    campaignMemberFrom,
    Case,
    CaseFilters,
    caseFrom,
    CaseInput,
    CaseUpdate,
    Contact,
    ContactFilters,
    contactFrom,
    ContactInput,
    Contract,
    contractFrom,
    Event,
    EventFilters,
    eventFrom,
    ExtraFields,
    extraFields,
    Filters,
    Lead,
    LeadFilters,
    leadFrom,
    LeadInput,
    LeadUpdate,
    lineItemFrom,
    Opportunity,
    OpportunityFilters,
    opportunityFrom,
    OpportunityLineItem,
    OpportunityLineItemFilters,
    OpportunityUpdate,
    Order,
    orderFrom,
    Pricebook,
    PricebookFilters,
    pricebookFrom,
    Product,
    ProductFilters,
    productFrom,
    Task,
    TaskFilters,
    taskFrom,
    typedSoql,
    User,
    UserFilters,
    userFrom,
    Writes,
    customOf,
} from "./objects";
import {
    aggregateFrom,
    AggregateResult,
    ApiDeleted,
    ApiQueryResult,
    ApiSaveResult,
    ApiSearchResult,
    ApiUpdated,
    BatchOutcome,
    batchFrom,
    DeletedRecord,
    DeletedRecords,
    actionFailure,
    failureFrom,
    FailureDetails,
    fieldsOf,
    flagAt,
    objectAt,
    Page,
    pageFrom,
    recordFrom,
    SalesforceRecord,
    statusCode,
    textAt,
    textField,
    UpdatedRecords,
    UpsertResult,
} from "./response";

import {
    Activity,
    activitiesFrom,
    taskSubtype,
    activityLimit,
    ActivityInput,
    ActivityOptions,
    activitySoql,
    domainOf,
    DownloadedFile,
    EmailInput,
    EventInput,
    feedBody,
    feedCursor,
    FeedOptions,
    FeedPage,
    feedPageFrom,
    feedPageSize,
    FileDownloadOptions,
    fileName,
    noteContent,
    PostOptions,
    recipients,
    UploadedFile,
    UploadOptions,
} from "./activity";
import {
    approvalFrom,
    ApprovalResult,
    ConvertedLead,
    convertedFrom,
    convertEnvelope,
    ConvertOptions,
    DecisionOptions,
    FlowInput,
    flowFrom,
    FlowResult,
    PENDING_FIELDS,
    PendingApproval,
    pendingFrom,
    PendingOptions,
    SubmitOptions,
} from "./process";
import {
    Dashboard,
    dashboardFrom,
    DashboardSummary,
    ListOptions,
    reportDescriptionFrom,
    ReportDescription,
    reportFilter,
    reportFrom,
    ReportResult,
    ReportSummary,
    RunReportOptions,
    withFilters,
} from "./reports";
import {
    CurrentUser,
    currentUserFrom,
    ListView,
    listViewsFrom,
    limitsFrom,
    ObjectDescription,
    objectDescriptionFrom,
    objectsFrom,
    ObjectSummary,
    OrgLimit,
} from "./metadata";

export { SalesforceError } from "./errors";
export { FieldValue, FieldWrite, PageOptions } from "./request";
export {
    ConditionOperator,
    Condition,
    OrderBy,
    QuerySpec,
    MeasureFunction,
    Measure,
    DateGroup,
    GroupKey,
    AggregateOrder,
    AggregateSpec,
    SearchObject,
    SearchSpec,
} from "./soql";
export {
    StandardRecord,
    Account,
    Contact,
    Lead,
    Opportunity,
    OpportunityLineItem,
    Product,
    Pricebook,
    Case,
    Task,
    Event,
    User,
    Campaign,
    CampaignMember,
    Contract,
    Order,
    AccountFilters,
    ContactFilters,
    LeadFilters,
    OpportunityFilters,
    CaseFilters,
    OpportunityLineItemFilters,
    ProductFilters,
    PricebookFilters,
    TaskFilters,
    EventFilters,
    UserFilters,
    CampaignFilters,
    CampaignMemberFilters,
    AccountRecordFilters,
    ContactInput,
    LeadInput,
    LeadUpdate,
    OpportunityUpdate,
    CaseInput,
    CaseUpdate,
} from "./objects";
export {
    SalesforceRecord,
    Page,
    AggregateRow,
    AggregateResult,
    BatchOutcome,
    RecordError,
    UpsertResult,
    UpdatedRecords,
    DeletedRecords,
    DeletedRecord,
} from "./response";

export {
    ActivityType,
    ActivityInput,
    EventInput,
    ActivityOptions,
    Activity,
    UploadOptions,
    UploadedFile,
    FileDownloadOptions,
    DownloadedFile,
    PostOptions,
    FeedOptions,
    FeedPost,
    FeedPage,
    EmailInput,
} from "./activity";
export {
    SubmitOptions,
    DecisionOptions,
    ApprovalResult,
    PendingOptions,
    PendingApproval,
    FlowInput,
    FlowResult,
    ConvertOptions,
    ConvertedLead,
} from "./process";
export {
    ReportOperator,
    ReportFilter,
    SavedFilter,
    RunReportOptions,
    ReportColumn,
    ReportTotal,
    ReportResult,
    ReportSummary,
    ReportDescription,
    ListOptions,
    DashboardSummary,
    Dashboard,
    DashboardComponent,
} from "./reports";
export {
    ObjectSummary,
    ObjectDescription,
    FieldDescription,
    ChildRelationship,
    RecordType,
    ListView,
    OrgLimit,
    CurrentUser,
} from "./metadata";

// The org's URL, set when the package is installed, and the slash that ends its host.
const ORG = orgUrl + "/";
const USER_AGENT = "submilli-salesforce/0.1.0";
const MAX_BATCH = 200;
const EXPORT_POLLS = 30;
const EXPORT_CHUNK_RECORDS = 10000;
const EXPORT_MAX_CHUNKS = 500;
// Salesforce takes at most 37.5 MB of file data in a JSON body (50 MB once base64-encoded).
const MAX_UPLOAD_BYTES = 37 * 1000 * 1000;

/** Options of `getRecord`. */
export interface GetRecordOptions {
    /** Fields to return; default every field the user may read. */
    fields?: readonly string[];
}

/** Options of the typed gets: extra fields, such as custom fields, returned in `custom`. */
export interface ReadOptions {
    /** Field API names or relationship paths, such as `Region__c` or `Account.Industry`. */
    fields?: readonly string[];
}

/** Options of the typed finds: extra fields and the page. */
export interface FindOptions extends PageOptions {
    /** Field API names or relationship paths, returned in each record's `custom`. */
    fields?: readonly string[];
}

/** Options of `getRelated`. */
export interface RelatedOptions extends PageOptions {
    /** Fields of the related records; default every field the user may read. */
    fields?: readonly string[];
}

/** One record of `updateRecords`. */
export interface RecordUpdate {
    /** Record id. */
    id: string;
    /** The fields to change. */
    values: readonly Readonly<FieldWrite>[];
}

/** Options of `exportQuery`. */
export interface ExportOptions {
    /** The `jobId` of an export that was not done, to continue it. Pass the same query and path with it. */
    jobId?: string;
}

/** The outcome of `exportQuery`. */
export interface ExportResult {
    /** The Bulk API job's id. */
    jobId: string;
    /** `UploadComplete`, `InProgress` or `JobComplete`. */
    state: string;
    /** True when the CSV file is written. While false, call `exportQuery` again with `{ jobId }`. */
    done: boolean;
    /** The CSV file, once written. */
    path: string;
    /** Rows written, without the header. */
    records: number;
}

// ---------------------------------------------------------------------------
// Records of any object
// ---------------------------------------------------------------------------

/**
 * Get one record of any object; null when it does not exist.
 * @param object Object API name, such as `Opportunity` or `Invoice__c`.
 * @param id Record id (15 or 18 characters).
 * @param options `fields` to return; default every field the user may read.
 * @returns The record, or null.
 * @capability salesforce.com/records.get { object: string, fields: string[], ownerId: string, accountId: string }
 */
export function getRecord(object: string, id: string, options: Readonly<GetRecordOptions> = {}): SalesforceRecord | null {
    const name = normalizeName(object, "object");
    const recordId = normalizeId(id, "id");
    const fields: ApiName[] = [];
    const keys: string[] = [];
    for (const field of options.fields ?? []) {
        const normalized = normalizeName(field, "fields");
        fields.push(normalized);
        keys.push(normalized.key);
    }
    const raw = fetchRecord(name.name, recordId);
    check("salesforce.com/records.get", {
        object: name.key, fields: sortedDistinct(keys), ownerId: ownerOf(raw), accountId: accountOf(name.key, recordId, raw),
    });
    if (raw === null) return null;
    const record = recordFrom(raw);
    if (fields.length === 0) return record;
    return { object: record.object, id: record.id, fields: customOf(record.fields, fields) };
}

/**
 * Create a record of any object.
 * @param object Object API name.
 * @param values The fields to write, by API name. `OwnerId` sets the owner (default the token's user).
 * @returns The new record's id.
 * @capability salesforce.com/records.create { object: string, fields: string[], ownerId: string, accountId: string }
 */
export function createRecord(object: string, values: readonly Readonly<FieldWrite>[]): string {
    const name = normalizeName(object, "object");
    const given: FieldWrite[] = [];
    for (const write of values) {
        const { field, value } = write;
        given.push({ field: field, value: value });
    }
    const prepared = prepareValues(given, "values");
    if (prepared.keys.length === 0) throw validationError("invalid_input", "values cannot be empty");
    refuseActivityLinks(prepared.keys, name.key, "values");
    const ownerId = idAmong(given, "ownerid", "values");
    const accountId = name.key === "account" ? "" : idAmong(given, "accountid", "values");
    check("salesforce.com/records.create", { object: name.key, fields: prepared.keys, ownerId: ownerId, accountId: accountId });
    return createdId(sfPost("/sobjects/" + name.name, prepared.body));
}

/**
 * Update a record of any object. Only the fields given change; `null` clears a
 * field. `OwnerId` and the fields its account comes from (`AccountId`; on tasks
 * and events also `WhatId` and `WhoId`) are refused, so the check's facts stay the record's.
 * @param object Object API name.
 * @param id Record id.
 * @param values The fields to write, by API name.
 * @capability salesforce.com/records.update { object: string, fields: string[], ownerId: string, accountId: string }
 */
export function updateRecord(object: string, id: string, values: readonly Readonly<FieldWrite>[]): void {
    const name = normalizeName(object, "object");
    const recordId = normalizeId(id, "id");
    const given: FieldWrite[] = [];
    for (const write of values) {
        const { field, value } = write;
        given.push({ field: field, value: value });
    }
    const prepared = prepareValues(given, "values");
    if (prepared.keys.length === 0) throw validationError("invalid_input", "values cannot be empty");
    refuseScopeChange(prepared.keys, name.key, "values");
    const raw = fetchRecord(name.name, recordId);
    check("salesforce.com/records.update", {
        object: name.key, fields: prepared.keys, ownerId: ownerOf(raw), accountId: accountOf(name.key, recordId, raw),
    });
    sfPatch("/sobjects/" + name.name + "/" + recordId, prepared.body);
}

/**
 * Delete a record of any object (Salesforce moves it to the recycle bin).
 * @param object Object API name.
 * @param id Record id.
 * @returns True when it was deleted, false when it did not exist.
 * @capability salesforce.com/records.delete { object: string, ownerId: string, accountId: string }
 */
export function deleteRecord(object: string, id: string): boolean {
    const name = normalizeName(object, "object");
    const recordId = normalizeId(id, "id");
    const raw = fetchRecord(name.name, recordId);
    check("salesforce.com/records.delete", { object: name.key, ownerId: ownerOf(raw), accountId: accountOf(name.key, recordId, raw) });
    if (raw === null) return false;
    const response = orgDelete("/sobjects/" + name.name + "/" + recordId);
    if (response.ok) return true;
    const error = errorOf(response);
    if (error.status === 404) return false;
    throw error;
}

/**
 * Create a record, or update the one whose external id field has this value.
 * The fields given replace an existing record's values; `OwnerId` and the
 * fields its account comes from are refused, as in `updateRecord`. The check
 * has the existing record's owner and account, or "" when there is none yet.
 * @param object Object API name.
 * @param externalIdField An external id field, such as `Customer_Number__c`.
 * @param externalId Its value.
 * @param values The fields to write, by API name.
 * @returns The record's id and whether it was created.
 * @capability salesforce.com/records.upsert { object: string, externalIdField: string, externalId: string, fields: string[], ownerId: string, accountId: string }
 */
export function upsertRecord(object: string, externalIdField: string, externalId: string, values: readonly Readonly<FieldWrite>[]): UpsertResult {
    const name = normalizeName(object, "object");
    const field = normalizeName(externalIdField, "externalIdField");
    const key = requireText(externalId, "externalId");
    if (key === "." || key === "..") throw validationError("invalid_input", "externalId cannot be . or ..");
    const given: FieldWrite[] = [];
    for (const write of values) {
        const { field, value } = write;
        given.push({ field: field, value: value });
    }
    const prepared = prepareValues(given, "values");
    if (prepared.keys.includes(field.key)) throw validationError("invalid_input", "values cannot set the external id field");
    refuseScopeChange(prepared.keys, name.key, "values");
    const existing = queryGet("SELECT FIELDS(STANDARD) FROM " + name.name + " WHERE " + field.name + " = " + quote(key) + " LIMIT 1", 200);
    const raw = existing.records.length === 0 ? null : existing.records[0];
    check("salesforce.com/records.upsert", {
        object: name.key, externalIdField: field.key, externalId: key, fields: prepared.keys,
        ownerId: ownerOf(raw), accountId: raw === null ? "" : accountOf(name.key, textField(raw, "Id"), raw),
    });
    let response: Response;
    try {
        response = sfPatch("/sobjects/" + name.name + "/" + field.name + "/" + encodeComponent(key), prepared.body);
    } catch (error) {
        // 300 Multiple Choices: its body lists the matching records' URLs.
        if (error instanceof SalesforceError && error.status === 300) {
            throw new SalesforceError("MULTIPLE_RECORDS", "more than one " + name.name + " has " + field.name + " " + JSON.stringify(key), [field.name], 300, false);
        }
        throw error;
    }
    if (response.body.trim().length === 0) {
        // An update answered with no body names no id: it is the record read for the check,
        // or, if one was created meanwhile, read back.
        return { id: raw === null ? lookupByExternalId(name.name, field.name, key) : textField(raw, "Id"), created: false };
    }
    const result = response.json<ApiSaveResult>();
    return { id: result.id ?? "", created: result.created === true || response.status === 201 };
}

/**
 * Create up to 200 records of one object in one request, all or none.
 * @param object Object API name.
 * @param records Each record's values.
 * @returns Each record's outcome, in order.
 * @capability salesforce.com/records.createMany { object: string, fields: string[], count: number, ownerIds: string[], accountIds: string[] }
 */
export function createRecords(object: string, records: readonly (readonly Readonly<FieldWrite>[])[]): BatchOutcome[] {
    const name = normalizeName(object, "object");
    const copies: FieldWrite[][] = [];
    for (const record of records) {
        const copy: FieldWrite[] = [];
        for (const write of record) {
            const { field, value } = write;
            copy.push({ field: field, value: value });
        }
        copies.push(copy);
    }
    batchSize(copies.length);
    const keys: string[] = [];
    const owners: string[] = [];
    const accounts: string[] = [];
    const body: Record<string, unknown>[] = [];
    for (const values of copies) {
        const prepared = prepareValues(values, "records");
        if (prepared.keys.length === 0) throw validationError("invalid_input", "a record's values cannot be empty");
        refuseActivityLinks(prepared.keys, name.key, "records");
        for (const key of prepared.keys) keys.push(key);
        owners.push(idAmong(values, "ownerid", "records"));
        accounts.push(name.key === "account" ? "" : idAmong(values, "accountid", "records"));
        body.push(withType(name.name, prepared.body));
    }
    check("salesforce.com/records.createMany", {
        object: name.key, fields: sortedDistinct(keys), count: copies.length,
        ownerIds: sortedDistinct(owners), accountIds: sortedDistinct(accounts),
    });
    return batchFrom(sfPost("/composite/sobjects", { allOrNone: true, records: body }).json<ApiSaveResult[]>());
}

/**
 * Update up to 200 records of one object in one request, all or none.
 * `OwnerId` and the fields an account comes from are refused, as in `updateRecord`.
 * A record that does not exist adds "" to `ownerIds` and `accountIds`.
 * @param object Object API name.
 * @param updates Each record's id and values.
 * @returns Each record's outcome, in order.
 * @capability salesforce.com/records.updateMany { object: string, fields: string[], count: number, ownerIds: string[], accountIds: string[] }
 */
export function updateRecords(object: string, updates: readonly Readonly<RecordUpdate>[]): BatchOutcome[] {
    const name = normalizeName(object, "object");
    const givenIds: string[] = [];
    const givenValues: FieldWrite[][] = [];
    for (const update of updates) {
        const { id, values } = update;
        const copy: FieldWrite[] = [];
        for (const write of values) {
            const { field, value } = write;
            copy.push({ field: field, value: value });
        }
        givenIds.push(id);
        givenValues.push(copy);
    }
    batchSize(givenIds.length);
    const keys: string[] = [];
    const ids: string[] = [];
    const body: Record<string, unknown>[] = [];
    for (let i = 0; i < givenIds.length; i += 1) {
        const id = normalizeId(givenIds[i], "updates id");
        if (ids.includes(id)) throw validationError("invalid_input", "updates repeats " + id);
        const prepared = prepareValues(givenValues[i], "updates values");
        if (prepared.keys.length === 0) throw validationError("invalid_input", "a record's values cannot be empty");
        refuseScopeChange(prepared.keys, name.key, "updates values");
        for (const key of prepared.keys) keys.push(key);
        ids.push(id);
        const record = withType(name.name, prepared.body);
        record["Id"] = id;
        body.push(record);
    }
    const owners: string[] = [];
    const accounts: string[] = [];
    const quoted: string[] = [];
    for (const id of ids) quoted.push("'" + id + "'");
    const found = queryGet("SELECT FIELDS(STANDARD) FROM " + name.name + " WHERE Id IN (" + quoted.join(", ") + ")", 200);
    if (!found.done) throw new SalesforceError("INCOMPLETE", "Salesforce returned only part of the records to check", [], 200, true);
    const seen: string[] = [];
    for (const raw of found.records) {
        const id = textField(raw, "Id");
        seen.push(id);
        owners.push(ownerOf(raw));
        accounts.push(accountOf(name.key, id, raw));
    }
    // A record not read back is checked as one that does not exist, as a single update is.
    for (const id of ids) {
        if (!seen.includes(id)) {
            owners.push("");
            accounts.push("");
        }
    }
    check("salesforce.com/records.updateMany", {
        object: name.key, fields: sortedDistinct(keys), count: givenIds.length,
        ownerIds: sortedDistinct(owners), accountIds: sortedDistinct(accounts),
    });
    return batchFrom(sfPatch("/composite/sobjects", { allOrNone: true, records: body }).json<ApiSaveResult[]>());
}

/**
 * Read a record's related records through a relationship, such as an
 * account's `Contacts` or `Opportunities`, or a lookup such as a contact's `Account`.
 * @param object Object API name of the record.
 * @param id Record id.
 * @param relationship Relationship name, such as `Contacts`.
 * @param options `fields` of the related records, and the page.
 * @returns One page of related records (a lookup gives at most one).
 * @capability salesforce.com/records.related { object: string, relationship: string, ownerId: string, accountId: string }
 */
export function getRelated(object: string, id: string, relationship: string, options: Readonly<RelatedOptions> = {}): Page<SalesforceRecord> {
    const name = normalizeName(object, "object");
    const recordId = normalizeId(id, "id");
    const related = normalizeName(relationship, "relationship");
    const { fields: requested, pageSize, cursor } = options;
    const fields: string[] = [];
    for (const field of requested ?? []) fields.push(normalizeName(field, "fields").name);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    const raw = fetchRecord(name.name, recordId);
    check("salesforce.com/records.related", {
        object: name.key, relationship: related.key, ownerId: ownerOf(raw), accountId: accountOf(name.key, recordId, raw),
    });
    if (raw === null) return { records: [], totalSize: 0, done: true, nextCursor: null };
    if (window.cursor !== null) return pageFrom(cursorGet(window.cursor, window.pageSize), recordFrom);
    let path = "/sobjects/" + name.name + "/" + recordId + "/" + related.name;
    if (fields.length > 0) path += "?fields=" + encodeComponent(fields.join(","));
    const response = okOrNull(orgGet(path, pageHeaders(window.pageSize)));
    if (response === null) return { records: [], totalSize: 0, done: true, nextCursor: null };
    const body = response.json<Record<string, unknown>>();
    if (Array.isArray(body["records"])) return pageFrom(response.json<ApiQueryResult>(), recordFrom);
    return { records: [recordFrom(body)], totalSize: 1, done: true, nextCursor: null };
}

/**
 * List the ids of an object's records created or updated in a window of at
 * most 30 days, within the last 30 days.
 * @param object Object API name.
 * @param start Window start, a date-time with a zone.
 * @param end Window end.
 * @returns The ids and the end of the window covered.
 * @capability salesforce.com/records.updated { object: string }
 */
export function getUpdated(object: string, start: string, end: string): UpdatedRecords {
    const name = normalizeName(object, "object");
    const window = changeWindow(start, end);
    check("salesforce.com/records.updated", { object: name.key });
    const result = sfGet("/sobjects/" + name.name + "/updated/" + window).json<ApiUpdated>();
    return { ids: result.ids, latestDateCovered: result.latestDateCovered };
}

/**
 * List an object's records deleted in a window of at most 30 days, within the
 * last 15 days.
 * @param object Object API name.
 * @param start Window start, a date-time with a zone.
 * @param end Window end.
 * @returns The deleted records and the window covered.
 * @capability salesforce.com/records.deleted { object: string }
 */
export function getDeleted(object: string, start: string, end: string): DeletedRecords {
    const name = normalizeName(object, "object");
    const window = changeWindow(start, end);
    check("salesforce.com/records.deleted", { object: name.key });
    const result = sfGet("/sobjects/" + name.name + "/deleted/" + window).json<ApiDeleted>();
    const records: DeletedRecord[] = [];
    for (const record of result.deletedRecords) records.push({ id: record.id, deletedDate: record.deletedDate });
    return { records: records, earliestDateAvailable: result.earliestDateAvailable, latestDateCovered: result.latestDateCovered };
}

// ---------------------------------------------------------------------------
// Typed standard objects
// ---------------------------------------------------------------------------

/**
 * Find accounts, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of accounts.
 * @capability salesforce.com/accounts.find { fields: string[], ownerId: string }
 */
export function findAccounts(filters: Readonly<AccountFilters> = {}, options: Readonly<FindOptions> = {}): Page<Account> {
    const where = new Filters();
    where.contains("Name", filters.name, "name");
    const ownerId = where.id("OwnerId", filters.ownerId, "ownerId");
    where.text("Industry", filters.industry, "industry");
    where.text("Type", filters.type, "type");
    where.dateTime("LastModifiedDate", ">", filters.modifiedAfter, "modifiedAfter");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/accounts.find", { fields: extra.keys, ownerId: ownerId });
    return findTyped("Account", where.conditions, extra, window, accountFrom);
}

/**
 * Get an account; null when it does not exist.
 * @param id Account id.
 * @param options Extra `fields`.
 * @returns The account, or null.
 * @capability salesforce.com/accounts.get { fields: string[], ownerId: string, accountId: string }
 */
export function getAccount(id: string, options: Readonly<ReadOptions> = {}): Account | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Account", recordId, extra);
    const account = fields === null ? null : accountFrom(fields, extra.requested);
    check("salesforce.com/accounts.get", { fields: extra.keys, ownerId: account === null ? "" : account.ownerId ?? "", accountId: recordId });
    return account;
}

/**
 * Find contacts, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of contacts.
 * @capability salesforce.com/contacts.find { fields: string[], accountId: string }
 */
export function findContacts(filters: Readonly<ContactFilters> = {}, options: Readonly<FindOptions> = {}): Page<Contact> {
    const where = new Filters();
    const accountId = where.id("AccountId", filters.accountId, "accountId");
    where.text("Email", filters.email, "email");
    where.contains("Name", filters.name, "name");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/contacts.find", { fields: extra.keys, accountId: accountId });
    return findTyped("Contact", where.conditions, extra, window, contactFrom);
}

/**
 * Get a contact; null when it does not exist.
 * @param id Contact id.
 * @param options Extra `fields`.
 * @returns The contact, or null.
 * @capability salesforce.com/contacts.get { fields: string[], ownerId: string, accountId: string }
 */
export function getContact(id: string, options: Readonly<ReadOptions> = {}): Contact | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Contact", recordId, extra);
    const contact = fields === null ? null : contactFrom(fields, extra.requested);
    check("salesforce.com/contacts.get", {
        fields: extra.keys, ownerId: contact === null ? "" : contact.ownerId ?? "", accountId: contact === null ? "" : contact.accountId ?? "",
    });
    return contact;
}

/**
 * Create a contact.
 * @param input The contact's fields; `custom` sets others by API name.
 * @returns The new contact's id.
 * @capability salesforce.com/contacts.create { accountId: string, ownerId: string, fields: string[] }
 */
export function createContact(input: Readonly<ContactInput>): string {
    const {
        lastName, firstName, accountId: account, email, phone, mobilePhone, title, department, leadSource, description,
        ownerId: owner, custom,
    } = input;
    const extra: FieldWrite[] = [];
    for (const write of custom ?? []) {
        const { field, value } = write;
        extra.push({ field: field, value: value });
    }
    const accountId = account === undefined ? "" : normalizeId(account, "accountId");
    const ownerId = owner === undefined ? "" : normalizeId(owner, "ownerId");
    const writes = new Writes();
    writes.set("LastName", requireText(lastName, "lastName"));
    writes.set("FirstName", firstName);
    writes.set("AccountId", accountId.length > 0 ? accountId : undefined);
    writes.set("Email", email);
    writes.set("Phone", phone);
    writes.set("MobilePhone", mobilePhone);
    writes.set("Title", title);
    writes.set("Department", department);
    writes.set("LeadSource", leadSource);
    writes.set("Description", description);
    writes.set("OwnerId", ownerId.length > 0 ? ownerId : undefined);
    const prepared = writes.prepare(extra, "input");
    check("salesforce.com/contacts.create", { accountId: accountId, ownerId: ownerId, fields: prepared.keys });
    return createdId(sfPost("/sobjects/Contact", prepared.body));
}

/**
 * Find leads, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of leads.
 * @capability salesforce.com/leads.find { fields: string[], ownerId: string }
 */
export function findLeads(filters: Readonly<LeadFilters> = {}, options: Readonly<FindOptions> = {}): Page<Lead> {
    const where = new Filters();
    const ownerId = where.id("OwnerId", filters.ownerId, "ownerId");
    where.text("Status", filters.status, "status");
    where.text("Email", filters.email, "email");
    where.contains("Company", filters.company, "company");
    where.flag("IsConverted", filters.isConverted);
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/leads.find", { fields: extra.keys, ownerId: ownerId });
    return findTyped("Lead", where.conditions, extra, window, leadFrom);
}

/**
 * Get a lead; null when it does not exist.
 * @param id Lead id.
 * @param options Extra `fields`.
 * @returns The lead, or null.
 * @capability salesforce.com/leads.get { fields: string[], ownerId: string }
 */
export function getLead(id: string, options: Readonly<ReadOptions> = {}): Lead | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Lead", recordId, extra);
    const lead = fields === null ? null : leadFrom(fields, extra.requested);
    check("salesforce.com/leads.get", { fields: extra.keys, ownerId: lead === null ? "" : lead.ownerId ?? "" });
    return lead;
}

/**
 * Create a lead.
 * @param input The lead's fields; `custom` sets others by API name.
 * @returns The new lead's id.
 * @capability salesforce.com/leads.create { ownerId: string, status: string, fields: string[] }
 */
export function createLead(input: Readonly<LeadInput>): string {
    const {
        lastName, company, firstName, email, phone, title, status: givenStatus, leadSource, industry, rating, description,
        ownerId: owner, custom,
    } = input;
    const extra: FieldWrite[] = [];
    for (const write of custom ?? []) {
        const { field, value } = write;
        extra.push({ field: field, value: value });
    }
    const ownerId = owner === undefined ? "" : normalizeId(owner, "ownerId");
    const status = givenStatus === undefined ? "" : requireText(givenStatus, "status");
    const writes = new Writes();
    writes.set("LastName", requireText(lastName, "lastName"));
    writes.set("Company", requireText(company, "company"));
    writes.set("FirstName", firstName);
    writes.set("Email", email);
    writes.set("Phone", phone);
    writes.set("Title", title);
    writes.set("Status", status.length > 0 ? status : undefined);
    writes.set("LeadSource", leadSource);
    writes.set("Industry", industry);
    writes.set("Rating", rating);
    writes.set("Description", description);
    writes.set("OwnerId", ownerId.length > 0 ? ownerId : undefined);
    const prepared = writes.prepare(extra, "input");
    check("salesforce.com/leads.create", { ownerId: ownerId, status: status, fields: prepared.keys });
    return createdId(sfPost("/sobjects/Lead", prepared.body));
}

/**
 * Update a lead. A field left out keeps its value; `null` clears it.
 * @param id Lead id.
 * @param changes The fields to change.
 * @capability salesforce.com/leads.update { ownerId: string, status: string, previousStatus: string, fields: string[] }
 */
export function updateLead(id: string, changes: Readonly<LeadUpdate>): void {
    const recordId = normalizeId(id, "id");
    const {
        firstName, lastName, company, email, phone, title, status: givenStatus, leadSource, industry, rating, description, custom,
    } = changes;
    const extra: FieldWrite[] = [];
    for (const write of custom ?? []) {
        const { field, value } = write;
        extra.push({ field: field, value: value });
    }
    const status = givenStatus === undefined ? "" : requireText(givenStatus, "status");
    const writes = new Writes();
    writes.set("FirstName", firstName);
    writes.set("LastName", lastName === undefined ? undefined : requireText(lastName, "lastName"));
    writes.set("Company", company === undefined ? undefined : requireText(company, "company"));
    writes.set("Email", email);
    writes.set("Phone", phone);
    writes.set("Title", title);
    writes.set("Status", status.length > 0 ? status : undefined);
    writes.set("LeadSource", leadSource);
    writes.set("Industry", industry);
    writes.set("Rating", rating);
    writes.set("Description", description);
    const prepared = writes.prepare(extra, "changes");
    const current = lookup("SELECT Id, OwnerId, Status FROM Lead", recordId);
    check("salesforce.com/leads.update", {
        ownerId: ownerOf(current), status: status, previousStatus: textOf(current, "Status"), fields: prepared.keys,
    });
    sfPatch("/sobjects/Lead/" + recordId, prepared.body);
}

/**
 * Find opportunities, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of opportunities.
 * @capability salesforce.com/opportunities.find { fields: string[], accountId: string, ownerId: string }
 */
export function findOpportunities(filters: Readonly<OpportunityFilters> = {}, options: Readonly<FindOptions> = {}): Page<Opportunity> {
    const where = new Filters();
    const accountId = where.id("AccountId", filters.accountId, "accountId");
    const ownerId = where.id("OwnerId", filters.ownerId, "ownerId");
    where.text("StageName", filters.stage, "stage");
    where.flag("IsClosed", filters.isClosed);
    where.flag("IsWon", filters.isWon);
    where.date("CloseDate", ">=", filters.closeAfter, "closeAfter");
    where.date("CloseDate", "<=", filters.closeBefore, "closeBefore");
    where.atLeast("Amount", filters.minAmount, "minAmount");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/opportunities.find", { fields: extra.keys, accountId: accountId, ownerId: ownerId });
    return findTyped("Opportunity", where.conditions, extra, window, opportunityFrom);
}

/**
 * Get an opportunity; null when it does not exist.
 * @param id Opportunity id.
 * @param options Extra `fields`.
 * @returns The opportunity, or null.
 * @capability salesforce.com/opportunities.get { fields: string[], ownerId: string, accountId: string }
 */
export function getOpportunity(id: string, options: Readonly<ReadOptions> = {}): Opportunity | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Opportunity", recordId, extra);
    const opportunity = fields === null ? null : opportunityFrom(fields, extra.requested);
    check("salesforce.com/opportunities.get", {
        fields: extra.keys, ownerId: opportunity === null ? "" : opportunity.ownerId ?? "",
        accountId: opportunity === null ? "" : opportunity.accountId ?? "",
    });
    return opportunity;
}

/**
 * Update an opportunity, such as its stage, close date or amount. A field left
 * out keeps its value; `null` clears it.
 * @param id Opportunity id.
 * @param changes The fields to change.
 * @capability salesforce.com/opportunities.update { accountId: string, ownerId: string, stage: string, previousStage: string, fields: string[] }
 */
export function updateOpportunity(id: string, changes: Readonly<OpportunityUpdate>): void {
    const recordId = normalizeId(id, "id");
    const { name, stage: givenStage, closeDate, amount, probability, nextStep, type, leadSource, description, custom } = changes;
    const extra: FieldWrite[] = [];
    for (const write of custom ?? []) {
        const { field, value } = write;
        extra.push({ field: field, value: value });
    }
    const stage = givenStage === undefined ? "" : requireText(givenStage, "stage");
    const writes = new Writes();
    writes.set("Name", name === undefined ? undefined : requireText(name, "name"));
    writes.set("StageName", stage.length > 0 ? stage : undefined);
    writes.setDate("CloseDate", closeDate, "closeDate");
    writes.set("Amount", amount);
    writes.set("Probability", probability);
    writes.set("NextStep", nextStep);
    writes.set("Type", type);
    writes.set("LeadSource", leadSource);
    writes.set("Description", description);
    // The check's accountId is the deal's current account; it never moves here.
    writes.set("AccountId", undefined);
    const prepared = writes.prepare(extra, "changes");
    const current = lookup("SELECT Id, OwnerId, AccountId, StageName FROM Opportunity", recordId);
    check("salesforce.com/opportunities.update", {
        accountId: textOf(current, "AccountId"), ownerId: ownerOf(current), stage: stage,
        previousStage: textOf(current, "StageName"), fields: prepared.keys,
    });
    sfPatch("/sobjects/Opportunity/" + recordId, prepared.body);
}

/**
 * Find an opportunity's products.
 * @param filters The opportunity.
 * @param options Extra `fields` and the page.
 * @returns One page of line items.
 * @capability salesforce.com/opportunityLineItems.find { fields: string[], opportunityId: string }
 */
export function findOpportunityLineItems(filters: Readonly<OpportunityLineItemFilters>, options: Readonly<FindOptions> = {}): Page<OpportunityLineItem> {
    const where = new Filters();
    const opportunityId = where.id("OpportunityId", filters.opportunityId, "opportunityId");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/opportunityLineItems.find", { fields: extra.keys, opportunityId: opportunityId });
    return findTyped("OpportunityLineItem", where.conditions, extra, window, lineItemFrom);
}

/**
 * Get an opportunity's product; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/opportunityLineItems.get { fields: string[], opportunityId: string }
 */
export function getOpportunityLineItem(id: string, options: Readonly<ReadOptions> = {}): OpportunityLineItem | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("OpportunityLineItem", recordId, extra);
    const found = fields === null ? null : lineItemFrom(fields, extra.requested);
    check("salesforce.com/opportunityLineItems.get", { fields: extra.keys, opportunityId: found === null ? "" : found.opportunityId ?? "" });
    return found;
}

/**
 * Find products.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of products.
 * @capability salesforce.com/products.find { fields: string[] }
 */
export function findProducts(filters: Readonly<ProductFilters> = {}, options: Readonly<FindOptions> = {}): Page<Product> {
    const where = new Filters();
    where.contains("Name", filters.name, "name");
    where.text("Family", filters.family, "family");
    where.flag("IsActive", filters.isActive);
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/products.find", { fields: extra.keys });
    return findTyped("Product2", where.conditions, extra, window, productFrom);
}

/**
 * Get a product; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/products.get { fields: string[] }
 */
export function getProduct(id: string, options: Readonly<ReadOptions> = {}): Product | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Product2", recordId, extra);
    const found = fields === null ? null : productFrom(fields, extra.requested);
    check("salesforce.com/products.get", { fields: extra.keys });
    return found;
}

/**
 * Find price books.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of price books.
 * @capability salesforce.com/pricebooks.find { fields: string[] }
 */
export function findPricebooks(filters: Readonly<PricebookFilters> = {}, options: Readonly<FindOptions> = {}): Page<Pricebook> {
    const where = new Filters();
    where.flag("IsActive", filters.isActive);
    where.flag("IsStandard", filters.isStandard);
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/pricebooks.find", { fields: extra.keys });
    return findTyped("Pricebook2", where.conditions, extra, window, pricebookFrom);
}

/**
 * Get a price book; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/pricebooks.get { fields: string[] }
 */
export function getPricebook(id: string, options: Readonly<ReadOptions> = {}): Pricebook | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Pricebook2", recordId, extra);
    const found = fields === null ? null : pricebookFrom(fields, extra.requested);
    check("salesforce.com/pricebooks.get", { fields: extra.keys });
    return found;
}

/**
 * Find cases, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of cases.
 * @capability salesforce.com/cases.find { fields: string[], accountId: string, ownerId: string }
 */
export function findCases(filters: Readonly<CaseFilters> = {}, options: Readonly<FindOptions> = {}): Page<Case> {
    const where = new Filters();
    const accountId = where.id("AccountId", filters.accountId, "accountId");
    const ownerId = where.id("OwnerId", filters.ownerId, "ownerId");
    where.id("ContactId", filters.contactId, "contactId");
    where.text("Status", filters.status, "status");
    where.text("Priority", filters.priority, "priority");
    where.flag("IsClosed", filters.isClosed);
    where.dateTime("CreatedDate", ">", filters.createdAfter, "createdAfter");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/cases.find", { fields: extra.keys, accountId: accountId, ownerId: ownerId });
    return findTyped("Case", where.conditions, extra, window, caseFrom);
}

/**
 * Get a case; null when it does not exist.
 * @param id Case id.
 * @param options Extra `fields`.
 * @returns The case, or null.
 * @capability salesforce.com/cases.get { fields: string[], ownerId: string, accountId: string }
 */
export function getCase(id: string, options: Readonly<ReadOptions> = {}): Case | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Case", recordId, extra);
    const found = fields === null ? null : caseFrom(fields, extra.requested);
    check("salesforce.com/cases.get", {
        fields: extra.keys, ownerId: found === null ? "" : found.ownerId ?? "", accountId: found === null ? "" : found.accountId ?? "",
    });
    return found;
}

/**
 * Create a case.
 * @param input The case's fields; `custom` sets others by API name.
 * @returns The new case's id.
 * @capability salesforce.com/cases.create { accountId: string, ownerId: string, fields: string[] }
 */
export function createCase(input: Readonly<CaseInput>): string {
    const {
        subject, description, status, priority, origin, type, reason, accountId: account, contactId, ownerId: owner, custom,
    } = input;
    const extra: FieldWrite[] = [];
    for (const write of custom ?? []) {
        const { field, value } = write;
        extra.push({ field: field, value: value });
    }
    const accountId = account === undefined ? "" : normalizeId(account, "accountId");
    const ownerId = owner === undefined ? "" : normalizeId(owner, "ownerId");
    const writes = new Writes();
    writes.set("Subject", requireText(subject, "subject"));
    writes.set("Description", description);
    writes.set("Status", status);
    writes.set("Priority", priority);
    writes.set("Origin", origin);
    writes.set("Type", type);
    writes.set("Reason", reason);
    writes.set("AccountId", accountId.length > 0 ? accountId : undefined);
    writes.setId("ContactId", contactId, "contactId");
    writes.set("OwnerId", ownerId.length > 0 ? ownerId : undefined);
    const prepared = writes.prepare(extra, "input");
    check("salesforce.com/cases.create", { accountId: accountId, ownerId: ownerId, fields: prepared.keys });
    return createdId(sfPost("/sobjects/Case", prepared.body));
}

/**
 * Update a case. A field left out keeps its value; `null` clears it.
 * @param id Case id.
 * @param changes The fields to change.
 * @capability salesforce.com/cases.update { accountId: string, ownerId: string, status: string, previousStatus: string, fields: string[] }
 */
export function updateCase(id: string, changes: Readonly<CaseUpdate>): void {
    const recordId = normalizeId(id, "id");
    const { subject, description, status: givenStatus, priority, origin, type, reason, contactId, custom } = changes;
    const extra: FieldWrite[] = [];
    for (const write of custom ?? []) {
        const { field, value } = write;
        extra.push({ field: field, value: value });
    }
    const status = givenStatus === undefined ? "" : requireText(givenStatus, "status");
    const writes = new Writes();
    writes.set("Subject", subject);
    writes.set("Description", description);
    writes.set("Status", status.length > 0 ? status : undefined);
    writes.set("Priority", priority);
    writes.set("Origin", origin);
    writes.set("Type", type);
    writes.set("Reason", reason);
    writes.setId("ContactId", contactId, "contactId");
    // The check's accountId is the case's current account; it never moves here.
    writes.set("AccountId", undefined);
    const prepared = writes.prepare(extra, "changes");
    const current = lookup("SELECT Id, OwnerId, AccountId, Status FROM Case", recordId);
    check("salesforce.com/cases.update", {
        accountId: textOf(current, "AccountId"), ownerId: ownerOf(current), status: status,
        previousStatus: textOf(current, "Status"), fields: prepared.keys,
    });
    sfPatch("/sobjects/Case/" + recordId, prepared.body);
}

/**
 * Find tasks, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of tasks.
 * @capability salesforce.com/tasks.find { fields: string[], ownerId: string, whatId: string }
 */
export function findTasks(filters: Readonly<TaskFilters> = {}, options: Readonly<FindOptions> = {}): Page<Task> {
    const where = new Filters();
    const whatId = where.id("WhatId", filters.whatId, "whatId");
    where.id("WhoId", filters.whoId, "whoId");
    const ownerId = where.id("OwnerId", filters.ownerId, "ownerId");
    where.text("Status", filters.status, "status");
    where.flag("IsClosed", filters.isClosed);
    where.date("ActivityDate", ">=", filters.dueAfter, "dueAfter");
    where.date("ActivityDate", "<=", filters.dueBefore, "dueBefore");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/tasks.find", { fields: extra.keys, ownerId: ownerId, whatId: whatId });
    return findTyped("Task", where.conditions, extra, window, taskFrom);
}

/**
 * Get a task; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/tasks.get { fields: string[], ownerId: string, accountId: string }
 */
export function getTask(id: string, options: Readonly<ReadOptions> = {}): Task | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Task", recordId, extra);
    const found = fields === null ? null : taskFrom(fields, extra.requested);
    check("salesforce.com/tasks.get", { fields: extra.keys, ownerId: found === null ? "" : found.ownerId ?? "", accountId: found === null ? "" : found.accountId ?? "" });
    return found;
}

/**
 * Find events, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of events.
 * @capability salesforce.com/events.find { fields: string[], ownerId: string, whatId: string }
 */
export function findEvents(filters: Readonly<EventFilters> = {}, options: Readonly<FindOptions> = {}): Page<Event> {
    const where = new Filters();
    const whatId = where.id("WhatId", filters.whatId, "whatId");
    where.id("WhoId", filters.whoId, "whoId");
    const ownerId = where.id("OwnerId", filters.ownerId, "ownerId");
    where.dateTime("StartDateTime", ">=", filters.startAfter, "startAfter");
    where.dateTime("StartDateTime", "<=", filters.startBefore, "startBefore");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/events.find", { fields: extra.keys, ownerId: ownerId, whatId: whatId });
    return findTyped("Event", where.conditions, extra, window, eventFrom);
}

/**
 * Get an event; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/events.get { fields: string[], ownerId: string, accountId: string }
 */
export function getEvent(id: string, options: Readonly<ReadOptions> = {}): Event | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Event", recordId, extra);
    const found = fields === null ? null : eventFrom(fields, extra.requested);
    check("salesforce.com/events.get", { fields: extra.keys, ownerId: found === null ? "" : found.ownerId ?? "", accountId: found === null ? "" : found.accountId ?? "" });
    return found;
}

/**
 * Find users of the org.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of users.
 * @capability salesforce.com/users.find { fields: string[] }
 */
export function findUsers(filters: Readonly<UserFilters> = {}, options: Readonly<FindOptions> = {}): Page<User> {
    const where = new Filters();
    where.contains("Name", filters.name, "name");
    where.text("Email", filters.email, "email");
    where.flag("IsActive", filters.isActive);
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/users.find", { fields: extra.keys });
    return findTyped("User", where.conditions, extra, window, userFrom);
}

/**
 * Get a user; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/users.get { fields: string[] }
 */
export function getUser(id: string, options: Readonly<ReadOptions> = {}): User | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("User", recordId, extra);
    const found = fields === null ? null : userFrom(fields, extra.requested);
    check("salesforce.com/users.get", { fields: extra.keys });
    return found;
}

/**
 * Find campaigns, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of campaigns.
 * @capability salesforce.com/campaigns.find { fields: string[], ownerId: string }
 */
export function findCampaigns(filters: Readonly<CampaignFilters> = {}, options: Readonly<FindOptions> = {}): Page<Campaign> {
    const where = new Filters();
    where.contains("Name", filters.name, "name");
    const ownerId = where.id("OwnerId", filters.ownerId, "ownerId");
    where.text("Status", filters.status, "status");
    where.text("Type", filters.type, "type");
    where.flag("IsActive", filters.isActive);
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/campaigns.find", { fields: extra.keys, ownerId: ownerId });
    return findTyped("Campaign", where.conditions, extra, window, campaignFrom);
}

/**
 * Get a campaign; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/campaigns.get { fields: string[], ownerId: string }
 */
export function getCampaign(id: string, options: Readonly<ReadOptions> = {}): Campaign | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Campaign", recordId, extra);
    const found = fields === null ? null : campaignFrom(fields, extra.requested);
    check("salesforce.com/campaigns.get", { fields: extra.keys, ownerId: found === null ? "" : found.ownerId ?? "" });
    return found;
}

/**
 * Find campaign members.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of campaign members.
 * @capability salesforce.com/campaignMembers.find { fields: string[], campaignId: string }
 */
export function findCampaignMembers(filters: Readonly<CampaignMemberFilters> = {}, options: Readonly<FindOptions> = {}): Page<CampaignMember> {
    const where = new Filters();
    const campaignId = where.id("CampaignId", filters.campaignId, "campaignId");
    where.id("LeadId", filters.leadId, "leadId");
    where.id("ContactId", filters.contactId, "contactId");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/campaignMembers.find", { fields: extra.keys, campaignId: campaignId });
    return findTyped("CampaignMember", where.conditions, extra, window, campaignMemberFrom);
}

/**
 * Get a campaign member; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/campaignMembers.get { fields: string[], campaignId: string }
 */
export function getCampaignMember(id: string, options: Readonly<ReadOptions> = {}): CampaignMember | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("CampaignMember", recordId, extra);
    const found = fields === null ? null : campaignMemberFrom(fields, extra.requested);
    check("salesforce.com/campaignMembers.get", { fields: extra.keys, campaignId: found === null ? "" : found.campaignId ?? "" });
    return found;
}

/**
 * Find contracts, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of contracts.
 * @capability salesforce.com/contracts.find { fields: string[], accountId: string, ownerId: string }
 */
export function findContracts(filters: Readonly<AccountRecordFilters> = {}, options: Readonly<FindOptions> = {}): Page<Contract> {
    const where = new Filters();
    const accountId = where.id("AccountId", filters.accountId, "accountId");
    const ownerId = where.id("OwnerId", filters.ownerId, "ownerId");
    where.text("Status", filters.status, "status");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/contracts.find", { fields: extra.keys, accountId: accountId, ownerId: ownerId });
    return findTyped("Contract", where.conditions, extra, window, contractFrom);
}

/**
 * Get a contract; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/contracts.get { fields: string[], ownerId: string, accountId: string }
 */
export function getContract(id: string, options: Readonly<ReadOptions> = {}): Contract | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Contract", recordId, extra);
    const found = fields === null ? null : contractFrom(fields, extra.requested);
    check("salesforce.com/contracts.get", { fields: extra.keys, ownerId: found === null ? "" : found.ownerId ?? "", accountId: found === null ? "" : found.accountId ?? "" });
    return found;
}

/**
 * Find orders, most recently changed first.
 * @param filters Every filter given must match.
 * @param options Extra `fields` and the page.
 * @returns One page of orders.
 * @capability salesforce.com/orders.find { fields: string[], accountId: string, ownerId: string }
 */
export function findOrders(filters: Readonly<AccountRecordFilters> = {}, options: Readonly<FindOptions> = {}): Page<Order> {
    const where = new Filters();
    const accountId = where.id("AccountId", filters.accountId, "accountId");
    const ownerId = where.id("OwnerId", filters.ownerId, "ownerId");
    where.text("Status", filters.status, "status");
    const { fields, pageSize, cursor } = options;
    const requested: string[] = [];
    for (const field of fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/orders.find", { fields: extra.keys, accountId: accountId, ownerId: ownerId });
    return findTyped("Order", where.conditions, extra, window, orderFrom);
}

/**
 * Get an order; null when it does not exist.
 * @param id Record id.
 * @param options Extra `fields`.
 * @returns The record, or null.
 * @capability salesforce.com/orders.get { fields: string[], ownerId: string, accountId: string }
 */
export function getOrder(id: string, options: Readonly<ReadOptions> = {}): Order | null {
    const recordId = normalizeId(id, "id");
    const requested: string[] = [];
    for (const field of options.fields ?? []) requested.push(field);
    const extra = extraFields(requested);
    const fields = readOne("Order", recordId, extra);
    const found = fields === null ? null : orderFrom(fields, extra.requested);
    check("salesforce.com/orders.get", { fields: extra.keys, ownerId: found === null ? "" : found.ownerId ?? "", accountId: found === null ? "" : found.accountId ?? "" });
    return found;
}

// ---------------------------------------------------------------------------
// Queries and search
// ---------------------------------------------------------------------------

/**
 * Query one object's records. The package writes the SOQL: names are checked
 * and every value is encoded, so `where` values never need escaping.
 * @param spec The object, fields, conditions, sort and limit.
 * @param page The page; pass the same `spec` with a `cursor`.
 * @returns One page of records.
 * @capability salesforce.com/query.run { object: string, fields: string[] }
 */
export function query(spec: Readonly<QuerySpec>, page: Readonly<PageOptions> = {}): Page<SalesforceRecord> {
    // Copied once, field by field: the checked spec is the spec sent.
    const { object, fields, where, orderBy, limit } = spec;
    const fieldsCopy: string[] = [];
    for (const field of fields) fieldsCopy.push(field);
    const whereCopy: Condition[] = [];
    for (const condition of where ?? []) {
        const { field, op, value, values, date, dateTime, dateLiteral } = condition;
        let list: (string | number)[] | undefined = undefined;
        if (values !== undefined) {
            const items: (string | number)[] = [];
            for (const item of values) items.push(item);
            list = items;
        }
        whereCopy.push({ field: field, op: op, value: value, values: list, date: date, dateTime: dateTime, dateLiteral: dateLiteral });
    }
    const orderCopy: OrderBy[] = [];
    for (const sort of orderBy ?? []) {
        const { field, direction, nulls } = sort;
        orderCopy.push({ field: field, direction: direction, nulls: nulls });
    }
    const prepared = buildQuery({ object: object, fields: fieldsCopy, where: whereCopy, orderBy: orderCopy, limit: limit });
    const { pageSize, cursor } = page;
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/query.run", { object: prepared.object, fields: prepared.fields });
    const result = queryPage(prepared.soql, window);
    return pageFrom(result, recordFrom);
}

/**
 * Count, sum, average, or find the minimum or maximum of records' fields,
 * optionally grouped, such as the pipeline's amount by stage or by close month.
 * @param spec The object, groups, measures, conditions, sort and limit.
 * @returns At most 2000 rows, keyed by the groups' and measures' labels.
 * @capability salesforce.com/query.aggregate { object: string, fields: string[] }
 */
export function aggregate(spec: Readonly<AggregateSpec>): AggregateResult {
    // Copied once, field by field: the checked spec is the spec sent.
    const { object, groupBy, measures, where, orderBy, limit } = spec;
    const groupCopy: GroupKey[] = [];
    for (const group of groupBy ?? []) {
        const { field, date } = group;
        groupCopy.push({ field: field, date: date });
    }
    const measureCopy: Measure[] = [];
    for (const measure of measures) {
        const { fn, field } = measure;
        measureCopy.push({ fn: fn, field: field });
    }
    const whereCopy: Condition[] = [];
    for (const condition of where ?? []) {
        const { field, op, value, values, date, dateTime, dateLiteral } = condition;
        let list: (string | number)[] | undefined = undefined;
        if (values !== undefined) {
            const items: (string | number)[] = [];
            for (const item of values) items.push(item);
            list = items;
        }
        whereCopy.push({ field: field, op: op, value: value, values: list, date: date, dateTime: dateTime, dateLiteral: dateLiteral });
    }
    const orderCopy: AggregateOrder[] = [];
    for (const sort of orderBy ?? []) {
        const { by, direction } = sort;
        orderCopy.push({ by: by, direction: direction });
    }
    const prepared = buildAggregate({
        object: object, groupBy: groupCopy, measures: measureCopy, where: whereCopy, orderBy: orderCopy, limit: limit,
    });
    check("salesforce.com/query.aggregate", { object: prepared.object, fields: prepared.fields });
    return aggregateFrom(queryGet(prepared.soql, 2000), prepared.groups, prepared.measures);
}

/**
 * Search text across objects, such as a name, email or phone number in
 * accounts, contacts and leads.
 * @param spec The text, the objects and their fields, and limits.
 * @returns The matching records, best matches first.
 * @capability salesforce.com/query.search { objects: string[], fields: string[] }
 */
export function search(spec: Readonly<SearchSpec>): SalesforceRecord[] {
    // Copied once, field by field: the checked spec is the spec sent.
    const { text, objects, limit } = spec;
    const objectCopy: SearchObject[] = [];
    for (const target of objects) {
        const { object, fields, limit: objectLimit } = target;
        let list: string[] | undefined = undefined;
        if (fields !== undefined) {
            const items: string[] = [];
            for (const field of fields) items.push(field);
            list = items;
        }
        objectCopy.push({ object: object, fields: list, limit: objectLimit });
    }
    const prepared = buildSearch({ text: text, objects: objectCopy, limit: limit });
    check("salesforce.com/query.search", { objects: prepared.objects, fields: prepared.fields });
    const result = sfPost("/parameterizedSearch", prepared.body).json<ApiSearchResult>();
    const records: SalesforceRecord[] = [];
    for (const raw of result.searchRecords) records.push(recordFrom(raw));
    return records;
}

/**
 * Export every record a query matches to a CSV file through the Bulk API, for
 * more records than pages can carry. Salesforce runs the job in the
 * background: while `done` is false, call again with the same query and path
 * and `{ jobId }`.
 * @param spec The query; the Bulk API does not sort, so `orderBy` is refused.
 * @param path The CSV file to write; its directory must exist.
 * @param options `jobId` of an export to continue.
 * @returns The job, its state, and once done the file and its row count.
 * @capability salesforce.com/query.export { object: string, fields: string[], path: string }
 */
export function exportQuery(spec: Readonly<QuerySpec>, path: string, options: Readonly<ExportOptions> = {}): ExportResult {
    // Copied once, field by field: the checked spec is the spec sent.
    const { object, fields, where, orderBy, limit } = spec;
    const fieldsCopy: string[] = [];
    for (const field of fields) fieldsCopy.push(field);
    const whereCopy: Condition[] = [];
    for (const condition of where ?? []) {
        const { field, op, value, values, date, dateTime, dateLiteral } = condition;
        let list: (string | number)[] | undefined = undefined;
        if (values !== undefined) {
            const items: (string | number)[] = [];
            for (const item of values) items.push(item);
            list = items;
        }
        whereCopy.push({ field: field, op: op, value: value, values: list, date: date, dateTime: dateTime, dateLiteral: dateLiteral });
    }
    const orderCopy: OrderBy[] = [];
    for (const sort of orderBy ?? []) {
        const { field, direction, nulls } = sort;
        orderCopy.push({ field: field, direction: direction, nulls: nulls });
    }
    if (orderCopy.length > 0) throw validationError("invalid_input", "exportQuery does not support orderBy");
    const prepared = buildQuery({ object: object, fields: fieldsCopy, where: whereCopy, limit: limit });
    const file = requireText(path, "path");
    const { jobId: given } = options;
    const jobId = given === undefined ? "" : normalizeId(given, "jobId");
    check("salesforce.com/query.export", { object: prepared.object, fields: prepared.fields, path: file });
    let id = jobId;
    if (id.length === 0) {
        const created = sfPost("/jobs/query", { operation: "query", query: prepared.soql, contentType: "CSV", lineEnding: "LF" });
        id = textField(created.json<Record<string, unknown>>(), "id");
    }
    let state = "";
    for (let poll = 0; poll < EXPORT_POLLS; poll += 1) {
        const job = sfGet("/jobs/query/" + id).json<Record<string, unknown>>();
        // A job given back must be this spec's: its results are read under this check.
        if (jobId.length > 0 && poll === 0 && !exportsSpec(job, prepared.object, prepared.soql)) {
            throw validationError("invalid_input", "jobId " + id + " is not an export of this query");
        }
        state = textField(job, "state");
        if (state !== "UploadComplete" && state !== "InProgress") break;
    }
    if (state === "Failed" || state === "Aborted") {
        throw new SalesforceError("EXPORT_" + state.toUpperCase(), "Salesforce export job " + id + " " + state, [], 0, false);
    }
    if (state !== "JobComplete") return { jobId: id, state: state, done: false, path: file, records: 0 };
    let locator = "";
    let rows = 0;
    for (let chunk = 0; chunk < EXPORT_MAX_CHUNKS; chunk += 1) {
        let resultPath = "/jobs/query/" + id + "/results?maxRecords=" + EXPORT_CHUNK_RECORDS.toString();
        if (locator.length > 0) resultPath += "&locator=" + encodeComponent(locator);
        const response = sfGet(resultPath);
        let text = response.body;
        if (chunk > 0) {
            // Every chunk repeats the header row; keep the first one only.
            const newline = text.indexOf("\n");
            text = newline < 0 ? "" : text.slice(newline + 1);
            appendText(file, text);
        } else {
            writeText(file, text);
        }
        rows += countRows(text, chunk === 0);
        locator = response.headers.get("sforce-locator") ?? "null";
        if (locator === "null" || locator.length === 0) return { jobId: id, state: state, done: true, path: file, records: rows };
    }
    throw new SalesforceError(
        "EXPORT_TOO_LARGE",
        "export job " + id + " has more than " + (EXPORT_CHUNK_RECORDS * EXPORT_MAX_CHUNKS).toString() + " records",
        [], 0, false,
    );
}

/**
 * Run a SOQL query as written. Meant for administrators: its capability has no
 * fields, so a rule cannot limit what it reads.
 * @param text The query.
 * @param page The page; pass the same query with a `cursor`.
 * @returns One page of records.
 * @capability salesforce.com/query.soql {}
 */
export function soql(text: string, page: Readonly<PageOptions> = {}): Page<SalesforceRecord> {
    const query = requireText(text, "text");
    const { pageSize, cursor } = page;
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/query.soql", {});
    const result = queryPage(query, window);
    return pageFrom(result, recordFrom);
}

/**
 * Run a SOSL search as written, such as `FIND {Acme} IN NAME FIELDS RETURNING Account(Id, Name)`.
 * Meant for administrators: its capability has no fields.
 * @param text The search.
 * @returns The matching records.
 * @capability salesforce.com/query.sosl {}
 */
export function sosl(text: string): SalesforceRecord[] {
    const search = requireText(text, "text");
    check("salesforce.com/query.sosl", {});
    const result = sfGet("/search/?q=" + encodeComponent(search)).json<ApiSearchResult>();
    const records: SalesforceRecord[] = [];
    for (const raw of result.searchRecords) records.push(recordFrom(raw));
    return records;
}

// ---------------------------------------------------------------------------
// Collaboration and activity
// ---------------------------------------------------------------------------

/**
 * Log a completed activity, such as a call or email, as a task on a record.
 * @param input The activity: its type, subject, record and person.
 * @returns The new task's id.
 * @capability salesforce.com/activities.log { type: string, object: string, accountId: string, fields: string[] }
 */
export function logActivity(input: Readonly<ActivityInput>): string {
    const { type, subject, whatId: what, whoId: who, description, date, custom } = input;
    const extra: FieldWrite[] = [];
    for (const write of custom ?? []) {
        const { field, value } = write;
        extra.push({ field: field, value: value });
    }
    const subtype = taskSubtype(type);
    const whatId = optionalId(what, "whatId");
    const whoId = optionalId(who, "whoId");
    const writes = new Writes();
    writes.set("TaskSubtype", subtype);
    writes.set("Subject", requireText(subject, "subject"));
    writes.set("Status", "Completed");
    writes.set("WhatId", whatId.length > 0 ? whatId : undefined);
    writes.set("WhoId", whoId.length > 0 ? whoId : undefined);
    writes.set("Description", description);
    writes.setDate("ActivityDate", date, "date");
    const prepared = writes.prepare(extra, "input");
    const facts = activityFacts(whatId, whoId);
    check("salesforce.com/activities.log", { type: type, object: facts.key, accountId: facts.accountId, fields: prepared.keys });
    return createdId(sfPost("/sobjects/Task", prepared.body));
}

/**
 * Create a calendar event, such as a meeting, on a record.
 * @param input The event: its subject, start and end, record and person.
 * @returns The new event's id.
 * @capability salesforce.com/activities.createEvent { object: string, accountId: string, fields: string[] }
 */
export function createEvent(input: Readonly<EventInput>): string {
    const { subject, start, end, whatId: what, whoId: who, location, description, custom } = input;
    const extra: FieldWrite[] = [];
    for (const write of custom ?? []) {
        const { field, value } = write;
        extra.push({ field: field, value: value });
    }
    const whatId = optionalId(what, "whatId");
    const whoId = optionalId(who, "whoId");
    const writes = new Writes();
    writes.set("Subject", requireText(subject, "subject"));
    writes.set("StartDateTime", requireDateTime(start, "start"));
    writes.set("EndDateTime", requireDateTime(end, "end"));
    writes.set("WhatId", whatId.length > 0 ? whatId : undefined);
    writes.set("WhoId", whoId.length > 0 ? whoId : undefined);
    writes.set("Location", location);
    writes.set("Description", description);
    const prepared = writes.prepare(extra, "input");
    const facts = activityFacts(whatId, whoId);
    check("salesforce.com/activities.createEvent", { object: facts.key, accountId: facts.accountId, fields: prepared.keys });
    return createdId(sfPost("/sobjects/Event", prepared.body));
}

/**
 * A record's activity history (completed tasks and past events, newest first),
 * or its open activities (upcoming first). An account's include those of its
 * contacts and opportunities.
 * @param recordId The record, such as an account, contact or opportunity.
 * @param options `open` for open activities, and a `limit`.
 * @returns The activities; empty when the record does not exist.
 * @capability salesforce.com/activities.list { object: string, accountId: string, ownerId: string }
 */
export function listActivities(recordId: string, options: Readonly<ActivityOptions> = {}): Activity[] {
    const id = normalizeId(recordId, "recordId");
    const { open, limit } = options;
    const max = activityLimit(limit);
    const facts = recordFacts(id);
    check("salesforce.com/activities.list", { object: facts.key, accountId: facts.accountId, ownerId: facts.ownerId });
    if (!facts.exists) return [];
    const result = queryGet(activitySoql(facts.object, id, open === true, max), 200);
    return result.records.length === 0 ? [] : activitiesFrom(result.records[0], open === true);
}

/**
 * Add a note to a record.
 * @param recordId The record, such as an account or opportunity.
 * @param title The note's title.
 * @param body Its text; each line becomes a paragraph.
 * @returns The note's id (a `ContentDocument` id).
 * @capability salesforce.com/notes.create { object: string, accountId: string, ownerId: string }
 */
export function createNote(recordId: string, title: string, body: string): string {
    const id = normalizeId(recordId, "recordId");
    const noteTitle = requireText(title, "title");
    const content = noteContent(body);
    const facts = recordFacts(id);
    check("salesforce.com/notes.create", { object: facts.key, accountId: facts.accountId, ownerId: facts.ownerId });
    const created = orgPost(dataPath() + "/sobjects/ContentNote", { Title: noteTitle, Content: content }, headers());
    if (created.status === 404) {
        // Salesforce answers a bare NOT_FOUND when the org has Notes turned off.
        throw new SalesforceError("NOT_FOUND", "this org has Notes turned off: Setup, Notes Settings, Enable Notes", [], 404, false);
    }
    const noteId = createdId(requireOk(created));
    const linked = orgPost(dataPath() + "/sobjects/ContentDocumentLink", { ContentDocumentId: noteId, LinkedEntityId: id, ShareType: "I" }, headers());
    if (!linked.ok) {
        // A note on no record is not what was asked for: remove it, and report why.
        orgDelete("/sobjects/ContentNote/" + noteId);
        throw errorOf(linked);
    }
    return noteId;
}

/**
 * Upload a file from the VFS and attach it to a record.
 * @param recordId The record, such as an account, opportunity or case.
 * @param path The VFS file, at most 37 MB.
 * @param options Its `title`; default its file name.
 * @returns The file's ids.
 * @capability salesforce.com/files.upload { object: string, accountId: string, ownerId: string, path: string }
 */
export function uploadFile(recordId: string, path: string, options: Readonly<UploadOptions> = {}): UploadedFile {
    const id = normalizeId(recordId, "recordId");
    const file = requireText(path, "path");
    const name = fileName(file);
    if (name.length === 0) throw validationError("invalid_input", "path must name a file");
    const { title } = options;
    const fileTitle = title === undefined ? name : requireText(title, "title");
    const facts = recordFacts(id);
    check("salesforce.com/files.upload", { object: facts.key, accountId: facts.accountId, ownerId: facts.ownerId, path: file });
    const metadata = exists(file) ? stat(file) : undefined;
    if (metadata === undefined || metadata.kind !== "file") throw validationError("file_not_found", "not a VFS file: " + file);
    if (metadata.size > MAX_UPLOAD_BYTES) throw validationError("file_too_large", "files above 37 MB cannot be uploaded through this API");
    const data = read(file).toBase64();
    const versionId = createdId(sfPost("/sobjects/ContentVersion", {
        Title: fileTitle, PathOnClient: name, VersionData: data, FirstPublishLocationId: id,
    }));
    const version = lookup("SELECT Id, ContentDocumentId FROM ContentVersion", versionId);
    return { contentDocumentId: textOf(version, "ContentDocumentId"), contentVersionId: versionId };
}

/**
 * Download a file's latest version to the VFS.
 * @param contentDocumentId The file (`ContentDocument`, `069…`), as `uploadFile` or a record's `ContentDocumentLinks` give it.
 * @param path Where to write it; its directory must exist.
 * @param options `overwrite` a file already there.
 * @returns What was written.
 * @capability salesforce.com/files.download { path: string }
 */
export function downloadFile(contentDocumentId: string, path: string, options: Readonly<FileDownloadOptions> = {}): DownloadedFile {
    const id = normalizeId(contentDocumentId, "contentDocumentId");
    const file = requireText(path, "path");
    const { overwrite } = options;
    check("salesforce.com/files.download", { path: file });
    const document = lookup("SELECT Id, Title, FileExtension, LatestPublishedVersionId FROM ContentDocument", id);
    if (document === null) throw new SalesforceError("NOT_FOUND", "Salesforce file " + id + " was not found", [], 404, false);
    const versionId = normalizeId(textOf(document, "LatestPublishedVersionId"), "LatestPublishedVersionId");
    const result = download(ORG + dataPath() + "/sobjects/ContentVersion/" + versionId + "/VersionData", file, {
        headers: headers(), overwrite: overwrite === true,
    });
    if (result.status < 200 || result.status >= 300) {
        // The body written is Salesforce's error, not the file.
        remove(file);
        throw new SalesforceError(statusCode(result.status), "Salesforce download failed: HTTP " + result.status.toString(), [], result.status, result.status === 429);
    }
    const extension = textOf(document, "FileExtension");
    return { path: file, bytes: result.bytesWritten, title: textOf(document, "Title"), fileExtension: extension.length > 0 ? extension : null };
}

/**
 * Post to a record's Chatter feed, optionally mentioning users.
 * @param recordId The record, such as an account, opportunity or case.
 * @param text The post.
 * @param options Users to `mention`, by id.
 * @returns The post's id.
 * @capability salesforce.com/feed.post { object: string, accountId: string, ownerId: string, mentions: string[] }
 */
export function postToFeed(recordId: string, text: string, options: Readonly<PostOptions> = {}): string {
    const id = normalizeId(recordId, "recordId");
    const message = requireText(text, "text");
    const { mentions: given } = options;
    const mentions: string[] = [];
    for (const user of given ?? []) {
        const userId = normalizeId(user, "mentions");
        if (!mentions.includes(userId)) mentions.push(userId);
    }
    const facts = recordFacts(id);
    check("salesforce.com/feed.post", {
        object: facts.key, accountId: facts.accountId, ownerId: facts.ownerId, mentions: sortedDistinct(mentions),
    });
    const body = { feedElementType: "FeedItem", subjectId: id, body: feedBody(message, mentions) };
    return textField(sfPost("/chatter/feed-elements", body).json<Record<string, unknown>>(), "id");
}

/**
 * Read a record's Chatter feed, newest first.
 * @param recordId The record.
 * @param options The page.
 * @returns One page of posts; empty when the record does not exist.
 * @capability salesforce.com/feed.read { object: string, accountId: string, ownerId: string }
 */
export function readFeed(recordId: string, options: Readonly<FeedOptions> = {}): FeedPage {
    const id = normalizeId(recordId, "recordId");
    const { pageSize, cursor } = options;
    const size = feedPageSize(pageSize);
    const token = feedCursor(cursor);
    const facts = recordFacts(id);
    check("salesforce.com/feed.read", { object: facts.key, accountId: facts.accountId, ownerId: facts.ownerId });
    if (!facts.exists) return { posts: [], nextCursor: null };
    let path = "/chatter/feeds/record/" + id + "/feed-elements?pageSize=" + size.toString();
    if (token.length > 0) path += "&page=" + encodeComponent(token);
    return feedPageFrom(sfGet(path).json<Record<string, unknown>>());
}

/**
 * Send a plain-text email as the token's user, logged on a record when `relatedTo` is given.
 * The check has every recipient's address and domain, and `domain`: the one
 * domain all recipients share, or "" when they are at several.
 * @param input The recipients, subject, body and record.
 * @capability salesforce.com/email.send { to: string[], domains: string[], domain: string, object: string, accountId: string }
 */
export function sendEmail(input: Readonly<EmailInput>): void {
    const { to, subject, body, relatedTo } = input;
    const given: string[] = [];
    for (const address of to) given.push(address);
    const addresses = recipients(given);
    const domains: string[] = [];
    for (const address of addresses) domains.push(domainOf(address));
    const emailSubject = requireText(subject, "subject");
    const emailBody = requireText(body, "body");
    const relatedId = optionalId(relatedTo, "relatedTo");
    // Salesforce logs the email as a task on the record (its WhatId), which a person cannot be.
    if (PERSON_PREFIXES.includes(relatedId.slice(0, 3))) {
        throw validationError("invalid_input", "relatedTo must be a record a task can be on, such as an account, opportunity or case; a contact, lead or user cannot be");
    }
    const facts = relatedId.length > 0 ? recordFacts(relatedId) : NO_RECORD;
    const distinctDomains = sortedDistinct(domains);
    check("salesforce.com/email.send", {
        to: sortedDistinct(addresses), domains: distinctDomains, domain: distinctDomains.length === 1 ? distinctDomains[0] : "",
        object: facts.key, accountId: facts.accountId,
    });
    const inputs: Record<string, unknown> = {
        emailAddresses: addresses.join(","), emailSubject: emailSubject, emailBody: emailBody, senderType: "CurrentUser",
    };
    if (relatedId.length > 0) {
        inputs["relatedRecordId"] = relatedId;
        inputs["logEmailOnSend"] = true;
    }
    runAction("/actions/standard/emailSimple", inputs, "sendEmail");
}

// ---------------------------------------------------------------------------
// Process and automation
// ---------------------------------------------------------------------------

/**
 * Submit a record for approval.
 * @param recordId The record, such as an opportunity or quote.
 * @param options A `comment`, the `processName`, and the first approver.
 * @returns The approval and its new work items.
 * @capability salesforce.com/approvals.submit { object: string, processName: string, accountId: string, ownerId: string }
 */
export function submitForApproval(recordId: string, options: Readonly<SubmitOptions> = {}): ApprovalResult {
    const id = normalizeId(recordId, "recordId");
    const { comment, processName, nextApproverIds, skipEntryCriteria } = options;
    const approvers: string[] = [];
    for (const approver of nextApproverIds ?? []) approvers.push(normalizeId(approver, "nextApproverIds"));
    const process = processName === undefined ? null : normalizeName(processName, "processName");
    if (skipEntryCriteria === true && process === null) throw validationError("invalid_input", "skipEntryCriteria needs processName");
    const facts = recordFacts(id);
    check("salesforce.com/approvals.submit", {
        object: facts.key, processName: process === null ? "" : process.key, accountId: facts.accountId, ownerId: facts.ownerId,
    });
    const request: Record<string, unknown> = { actionType: "Submit", contextId: id };
    if (comment !== undefined) request["comments"] = comment;
    if (process !== null) request["processDefinitionNameOrId"] = process.name;
    if (skipEntryCriteria === true) request["skipEntryCriteria"] = true;
    if (approvers.length > 0) request["nextApproverIds"] = approvers;
    return approvalAction(request);
}

/**
 * Approve a pending approval.
 * @param workItemId The work item, from `listPendingApprovals` or `submitForApproval`.
 * @param options A `comment`, and the next approver.
 * @returns The approval's new state.
 * @capability salesforce.com/approvals.approve { object: string, processName: string, accountId: string }
 */
export function approve(workItemId: string, options: Readonly<DecisionOptions> = {}): ApprovalResult {
    const id = normalizeId(workItemId, "workItemId");
    const { comment, nextApproverIds } = options;
    const approvers: string[] = [];
    for (const approver of nextApproverIds ?? []) approvers.push(normalizeId(approver, "nextApproverIds"));
    const item = workItemFacts(id);
    check("salesforce.com/approvals.approve", { object: item.object, processName: item.processName, accountId: item.accountId });
    return approvalAction(decision("Approve", id, comment, approvers));
}

/**
 * Reject a pending approval.
 * @param workItemId The work item, from `listPendingApprovals`.
 * @param options A `comment`.
 * @returns The approval's new state.
 * @capability salesforce.com/approvals.reject { object: string, processName: string, accountId: string }
 */
export function reject(workItemId: string, options: Readonly<DecisionOptions> = {}): ApprovalResult {
    const id = normalizeId(workItemId, "workItemId");
    const { comment } = options;
    const item = workItemFacts(id);
    check("salesforce.com/approvals.reject", { object: item.object, processName: item.processName, accountId: item.accountId });
    return approvalAction(decision("Reject", id, comment, []));
}

/**
 * List approvals waiting for a decision that the user can see, newest first.
 * @param options Only those of an `actorId`, and the page.
 * @returns One page of pending approvals.
 * @capability salesforce.com/approvals.listPending { actorId: string }
 */
export function listPendingApprovals(options: Readonly<PendingOptions> = {}): Page<PendingApproval> {
    const { actorId: actor, pageSize, cursor } = options;
    const actorId = optionalId(actor, "actorId");
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/approvals.listPending", { actorId: actorId });
    let soql = "SELECT " + PENDING_FIELDS + " FROM ProcessInstanceWorkitem";
    if (actorId.length > 0) soql += " WHERE ActorId = '" + actorId + "'";
    soql += " ORDER BY CreatedDate DESC";
    const result = queryPage(soql, window);
    return pageFrom(result, pendingFrom);
}

/**
 * Run an autolaunched flow by its API name, with its input variables.
 * @param name The flow's API name, such as `Escalate_Case`.
 * @param inputs Its input variables.
 * @returns Its output variables.
 * @capability salesforce.com/flows.run { flow: string, inputs: string[] }
 */
export function runFlow(name: string, inputs: readonly Readonly<FlowInput>[] = []): FlowResult {
    const flow = normalizeName(name, "name");
    const values: Record<string, unknown> = {};
    const keys: string[] = [];
    for (const input of inputs) {
        const { name: variable, value } = input;
        const key = normalizeName(variable, "inputs");
        if (keys.includes(key.key)) throw validationError("duplicate_field", "inputs repeats " + key.name);
        if (typeof value === "number" && !Number.isFinite(value)) throw validationError("invalid_input", "an input value must be finite");
        keys.push(key.key);
        values[key.name] = value;
    }
    check("salesforce.com/flows.run", { flow: flow.key, inputs: sortedDistinct(keys) });
    return flowFrom(runAction("/actions/custom/flow/" + flow.name, values, "runFlow"));
}

/**
 * Convert a lead into an account, a contact and, by default, an opportunity,
 * or merge it into an existing account and contact.
 * @param leadId The lead.
 * @param options Existing records to merge into, the opportunity, status and owner.
 * @returns The account, contact and opportunity.
 * @capability salesforce.com/leads.convert { ownerId: string, toOwnerId: string, accountId: string, contactId: string, createOpportunity: boolean }
 */
export function convertLead(leadId: string, options: Readonly<ConvertOptions> = {}): ConvertedLead {
    const id = normalizeId(leadId, "leadId");
    const { accountId: account, contactId: contact, createOpportunity, opportunityName, convertedStatus, ownerId: owner, sendNotificationEmail } = options;
    const accountId = optionalId(account, "accountId");
    const contactId = optionalId(contact, "contactId");
    if (contactId.length > 0 && accountId.length === 0) throw validationError("invalid_input", "contactId needs the contact's accountId");
    const toOwnerId = optionalId(owner, "ownerId");
    const opportunity = createOpportunity !== false;
    const opportunityTitle = opportunityName === undefined ? "" : requireText(opportunityName, "opportunityName");
    if (!opportunity && opportunityTitle.length > 0) throw validationError("invalid_input", "opportunityName needs createOpportunity");
    const givenStatus = convertedStatus === undefined ? "" : requireText(convertedStatus, "convertedStatus");
    const lead = lookup("SELECT Id, OwnerId FROM Lead", id);
    check("salesforce.com/leads.convert", {
        ownerId: ownerOf(lead), toOwnerId: toOwnerId, accountId: accountId, contactId: contactId, createOpportunity: opportunity,
    });
    let status = givenStatus;
    if (status.length === 0) {
        const found = queryGet("SELECT MasterLabel FROM LeadStatus WHERE IsConverted = true ORDER BY SortOrder LIMIT 1", 200);
        status = found.records.length === 0 ? "" : textField(found.records[0], "MasterLabel");
        if (status.length === 0) throw validationError("no_converted_status", "the org has no converted lead status");
    }
    const envelope = convertEnvelope(accessToken(), {
        leadId: id, accountId: accountId, contactId: contactId, convertedStatus: status, createOpportunity: opportunity,
        opportunityName: opportunityTitle, ownerId: toOwnerId, sendNotificationEmail: sendNotificationEmail === true,
    });
    const soapHeaders = new Map<string, string>();
    soapHeaders.set("Content-Type", "text/xml; charset=UTF-8");
    soapHeaders.set("SOAPAction", "\"\"");
    soapHeaders.set("User-Agent", USER_AGENT);
    const response = orgPost("services/Soap/u/" + apiVersion, envelope, soapHeaders);
    return convertedFrom(response.status, response.body);
}

/**
 * Give a record to another user or queue. The only operation that changes
 * `OwnerId`, so a rule on owners governs every reassignment.
 * @param object Object API name.
 * @param id Record id.
 * @param newOwnerId The new owner: a user (`005…`) or queue (`00G…`).
 * @capability salesforce.com/records.changeOwner { object: string, fromOwnerId: string, toOwnerId: string, accountId: string }
 */
export function changeOwner(object: string, id: string, newOwnerId: string): void {
    const name = normalizeName(object, "object");
    const recordId = normalizeId(id, "id");
    const toOwnerId = normalizeId(newOwnerId, "newOwnerId");
    const raw = fetchRecord(name.name, recordId);
    check("salesforce.com/records.changeOwner", {
        object: name.key, fromOwnerId: ownerOf(raw), toOwnerId: toOwnerId, accountId: accountOf(name.key, recordId, raw),
    });
    if (raw === null) throw new SalesforceError("NOT_FOUND", name.name + " " + recordId + " was not found", [], 404, false);
    sfPatch("/sobjects/" + name.name + "/" + recordId, { OwnerId: toOwnerId });
}

// ---------------------------------------------------------------------------
// Reports, dashboards and metadata
// ---------------------------------------------------------------------------

/**
 * List the reports the user can see, by name.
 * @param options Filter by `name` or `folder`, and the page.
 * @returns One page of reports.
 * @capability salesforce.com/reports.list {}
 */
export function listReports(options: Readonly<ListOptions> = {}): Page<ReportSummary> {
    const { name, folder, pageSize, cursor } = options;
    const where: string[] = [];
    if (name !== undefined) where.push("Name LIKE " + containsLiteral(requireText(name, "name")));
    if (folder !== undefined) where.push("FolderName = " + quote(requireText(folder, "folder")));
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/reports.list", {});
    let soql = "SELECT Id, Name, DeveloperName, FolderName, Format, Description, LastRunDate FROM Report";
    if (where.length > 0) soql += " WHERE " + where.join(" AND ");
    soql += " ORDER BY Name";
    const result = queryPage(soql, window);
    return pageFrom(result, (raw: Record<string, unknown>): ReportSummary => ({
        id: textField(raw, "Id"), name: textAt(raw, "Name"), developerName: textAt(raw, "DeveloperName"),
        folderName: textAt(raw, "FolderName"), format: textAt(raw, "Format"), description: textAt(raw, "Description"),
        lastRunDate: textAt(raw, "LastRunDate"),
    }));
}

/**
 * A report's columns, groupings, aggregates and saved filters, to choose `runReport` filters.
 * @param reportId The report (`00O…`).
 * @returns Its definition, or null when it does not exist.
 * @capability salesforce.com/reports.describe { reportId: string }
 */
export function describeReport(reportId: string): ReportDescription | null {
    const id = normalizeId(reportId, "reportId");
    check("salesforce.com/reports.describe", { reportId: id });
    const response = sfGetNullable("/analytics/reports/" + id + "/describe");
    return response === null ? null : reportDescriptionFrom(response.json<Record<string, unknown>>());
}

/**
 * Run a report: its detail rows, flattened with their group values, and its
 * subtotals and grand total.
 * @param reportId The report (`00O…`).
 * @param options Filters to add for this run, `includeDetails`, and `raw`.
 * @returns The result; `truncated` when Salesforce cut the rows at 2000.
 * @capability salesforce.com/reports.run { reportId: string }
 */
export function runReport(reportId: string, options: Readonly<RunReportOptions> = {}): ReportResult {
    const id = normalizeId(reportId, "reportId");
    const { filters, includeDetails, raw } = options;
    const added: Record<string, unknown>[] = [];
    for (const filter of filters ?? []) {
        const { column, operator, value } = filter;
        added.push(reportFilter({ column: column, operator: operator, value: value }));
    }
    const details = includeDetails !== false;
    check("salesforce.com/reports.run", { reportId: id });
    const path = "/analytics/reports/" + id + "?includeDetails=" + (details ? "true" : "false");
    let response: Response;
    if (added.length === 0) {
        response = sfGet(path);
    } else {
        const describe = sfGet("/analytics/reports/" + id + "/describe").json<Record<string, unknown>>();
        response = sfPost(path, { reportMetadata: withFilters(objectAt(describe, "reportMetadata"), added) });
    }
    const result = reportFrom(response.json<Record<string, unknown>>(), details);
    if (raw === true) result.raw = response.body;
    return result;
}

/**
 * List the dashboards the user can see, by title.
 * @param options Filter by `name` (title) or `folder`, and the page.
 * @returns One page of dashboards.
 * @capability salesforce.com/dashboards.list {}
 */
export function listDashboards(options: Readonly<ListOptions> = {}): Page<DashboardSummary> {
    const { name, folder, pageSize, cursor } = options;
    const where: string[] = [];
    if (name !== undefined) where.push("Title LIKE " + containsLiteral(requireText(name, "name")));
    if (folder !== undefined) where.push("FolderName = " + quote(requireText(folder, "folder")));
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/dashboards.list", {});
    let soql = "SELECT Id, Title, DeveloperName, FolderName, Description, LastModifiedDate FROM Dashboard";
    if (where.length > 0) soql += " WHERE " + where.join(" AND ");
    soql += " ORDER BY Title";
    const result = queryPage(soql, window);
    return pageFrom(result, (raw: Record<string, unknown>): DashboardSummary => ({
        id: textField(raw, "Id"), title: textAt(raw, "Title"), developerName: textAt(raw, "DeveloperName"),
        folderName: textAt(raw, "FolderName"), description: textAt(raw, "Description"), lastModifiedDate: textAt(raw, "LastModifiedDate"),
    }));
}

/**
 * A dashboard and the totals each component shows, from its last refresh.
 * @param dashboardId The dashboard (`01Z…`).
 * @returns The dashboard, or null when it does not exist.
 * @capability salesforce.com/dashboards.get { dashboardId: string }
 */
export function getDashboard(dashboardId: string): Dashboard | null {
    const id = normalizeId(dashboardId, "dashboardId");
    check("salesforce.com/dashboards.get", { dashboardId: id });
    const response = sfGetNullable("/analytics/dashboards/" + id);
    return response === null ? null : dashboardFrom(response.json<Record<string, unknown>>());
}

/**
 * List an object's list views, such as `My Opportunities`.
 * @param object Object API name.
 * @returns Its list views.
 * @capability salesforce.com/listViews.list { object: string }
 */
export function listListViews(object: string): ListView[] {
    const name = normalizeName(object, "object");
    check("salesforce.com/listViews.list", { object: name.key });
    return listViewsFrom(sfGet("/sobjects/" + name.name + "/listviews").json<Record<string, unknown>>());
}

/**
 * Read a list view's records, with its columns, filters and sort.
 * @param object Object API name.
 * @param listViewId The list view (`00B…`).
 * @param page The page; pass the same arguments with a `cursor`.
 * @returns One page of records.
 * @capability salesforce.com/listViews.run { object: string, listViewId: string }
 */
export function runListView(object: string, listViewId: string, page: Readonly<PageOptions> = {}): Page<SalesforceRecord> {
    const name = normalizeName(object, "object");
    const id = normalizeId(listViewId, "listViewId");
    const { pageSize, cursor } = page;
    const window = pageWindow({ pageSize: pageSize, cursor: cursor });
    check("salesforce.com/listViews.run", { object: name.key, listViewId: id });
    if (window.cursor !== null) return pageFrom(cursorGet(window.cursor, window.pageSize), recordFrom);
    const describe = sfGet("/sobjects/" + name.name + "/listviews/" + id + "/describe").json<Record<string, unknown>>();
    const soql = textAt(describe, "query");
    if (soql === null) throw new SalesforceError("LIST_VIEW_NOT_QUERYABLE", "list view " + id + " has no query", [], 0, false);
    return pageFrom(queryGet(soql, window.pageSize), recordFrom);
}

/**
 * List the org's objects the user can see, standard and custom.
 * @returns The objects.
 * @capability salesforce.com/objects.list {}
 */
export function listObjects(): ObjectSummary[] {
    check("salesforce.com/objects.list", {});
    return objectsFrom(sfGet("/sobjects").json<Record<string, unknown>>());
}

/**
 * An object's fields (with picklist values and lookups), relationships and record types.
 * @param object Object API name.
 * @returns The description, or null when the object does not exist.
 * @capability salesforce.com/objects.describe { object: string }
 */
export function describeObject(object: string): ObjectDescription | null {
    const name = normalizeName(object, "object");
    check("salesforce.com/objects.describe", { object: name.key });
    const response = sfGetNullable("/sobjects/" + name.name + "/describe");
    return response === null ? null : objectDescriptionFrom(response.json<Record<string, unknown>>());
}

/**
 * The org's API limits and what is left of them, such as `DailyApiRequests`.
 * @returns The limits, by name.
 * @capability salesforce.com/org.limits {}
 */
export function getLimits(): OrgLimit[] {
    check("salesforce.com/org.limits", {});
    return limitsFrom(sfGet("/limits").json<Record<string, unknown>>());
}

/**
 * The user the token acts as.
 * @returns The user.
 * @capability salesforce.com/org.currentUser {}
 */
export function getCurrentUser(): CurrentUser {
    check("salesforce.com/org.currentUser", {});
    return currentUserFrom(sfGet("/chatter/users/me").json<Record<string, unknown>>());
}

// ---------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------

function findTyped<T>(
    object: string,
    conditions: PreparedCondition[],
    extra: ExtraFields,
    window: PageWindow,
    map: (fields: Record<string, FieldValue>, requested: ApiName[]) => T,
): Page<T> {
    const result = queryPage(typedSoql(object, extra, conditions, "LastModifiedDate DESC"), window);
    return pageFrom(result, (raw: Record<string, unknown>): T => map(fieldsOf(raw), extra.requested));
}

function readOne(object: string, id: string, extra: ExtraFields): Record<string, FieldValue> | null {
    const soql = typedSoql(object, extra, [{ soql: "Id = '" + id + "'", key: "id" }], "") + " LIMIT 1";
    const result = queryGet(soql, 200);
    return result.records.length === 0 ? null : fieldsOf(result.records[0]);
}

function lookup(select: string, id: string): Record<string, unknown> | null {
    const result = queryGet(select + " WHERE Id = '" + id + "' LIMIT 1", 200);
    return result.records.length === 0 ? null : result.records[0];
}

function lookupByExternalId(object: string, field: string, value: string): string {
    const result = queryGet("SELECT Id FROM " + object + " WHERE " + field + " = " + quote(value) + " LIMIT 1", 200);
    return result.records.length === 0 ? "" : textField(result.records[0], "Id");
}

function fetchRecord(object: string, id: string): Record<string, unknown> | null {
    const response = sfGetNullable("/sobjects/" + object + "/" + id);
    return response === null ? null : response.json<Record<string, unknown>>();
}

// A record's owner, or "" when it has none (or does not exist).
function ownerOf(raw: Record<string, unknown> | null): string {
    return raw === null ? "" : textField(raw, "OwnerId");
}

// A record's account: its own id for an account, else its `AccountId`, or "".
function accountOf(objectKey: string, id: string, raw: Record<string, unknown> | null): string {
    if (raw === null) return "";
    return objectKey === "account" ? id : textField(raw, "AccountId");
}

function textOf(raw: Record<string, unknown> | null, field: string): string {
    return raw === null ? "" : textField(raw, field);
}

function withType(object: string, body: Record<string, unknown>): Record<string, unknown> {
    const record: Record<string, unknown> = { attributes: { type: object } };
    for (const field of Object.keys(body)) record[field] = body[field];
    return record;
}

function batchSize(count: number): void {
    if (count < 1 || count > MAX_BATCH) throw validationError("invalid_input", "a batch has 1 to 200 records, got " + count.toString());
}

function changeWindow(start: string, end: string): string {
    const from = requireDateTime(start, "start");
    const to = requireDateTime(end, "end");
    return "?start=" + encodeComponent(from) + "&end=" + encodeComponent(to);
}

// Whether a Bulk query job is the export of this query: its object, and its query when Salesforce returns it.
function exportsSpec(job: Record<string, unknown>, objectKey: string, soql: string): boolean {
    if (textField(job, "object").toLowerCase() !== objectKey) return false;
    const query = textAt(job, "query");
    return query === null || query === soql;
}

function countRows(text: string, withHeader: boolean): number {
    let lines = 0;
    for (const line of text.split("\n")) {
        if (line.length > 0) lines += 1;
    }
    return withHeader && lines > 0 ? lines - 1 : lines;
}

function createdId(response: Response): string {
    return response.json<ApiSaveResult>().id ?? "";
}

function queryGet(soql: string, pageSize: number): ApiQueryResult {
    return requireOk(orgGet("/query/?q=" + encodeComponent(soql), pageHeaders(pageSize))).json<ApiQueryResult>();
}

function cursorGet(cursor: string, pageSize: number): ApiQueryResult {
    return requireOk(orgGet("/query/" + cursor, pageHeaders(pageSize))).json<ApiQueryResult>();
}

// A page of a query: its first, or the one a cursor from an earlier page names.
function queryPage(soql: string, window: PageWindow): ApiQueryResult {
    return window.cursor === null ? queryGet(soql, window.pageSize) : cursorGet(window.cursor, window.pageSize);
}

// The REST API's path under the org's URL, without a leading slash.
function dataPath(): string {
    return "services/data/v" + apiVersion;
}

function sfGet(path: string): Response {
    return requireOk(orgGet(path, headers()));
}

function sfGetNullable(path: string): Response | null {
    return okOrNull(orgGet(path, headers()));
}

// A successful answer, or null for 404; any other error throws.
function okOrNull(response: Response): Response | null {
    if (response.ok) return response;
    const error = errorOf(response);
    if (error.status === 404) return null;
    throw error;
}

function sfPost(path: string, body: Record<string, unknown>): Response {
    return requireOk(orgPost(dataPath() + path, body, headers()));
}

function sfPatch(path: string, body: Record<string, unknown>): Response {
    return requireOk(patch(ORG + dataPath() + path, body, headers()));
}

// One call site per verb, each under the org's URL: `ORG` and then a path
// without a leading slash, so the compiler derives the org's host into the grants.
function orgGet(path: string, sent: Map<string, string>): Response {
    return get(ORG + dataPath() + path, sent);
}

function orgPost(path: string, body: string | Record<string, unknown>, sent: Map<string, string>): Response {
    return post(ORG + path, body, sent);
}

function orgDelete(path: string): Response {
    return httpDelete(ORG + dataPath() + path, headers());
}

function headers(): Map<string, string> {
    const map = new Map<string, string>();
    map.set("Authorization", "Bearer " + accessToken());
    map.set("Accept", "application/json");
    map.set("User-Agent", USER_AGENT);
    return map;
}

// The headers of a paged read: Salesforce's page size is a query option.
function pageHeaders(pageSize: number): Map<string, string> {
    const map = headers();
    map.set("Sforce-Query-Options", "batchSize=" + pageSize.toString());
    return map;
}

function requireOk(response: Response): Response {
    if (response.ok) return response;
    throw errorOf(response);
}

function errorOf(response: Response): SalesforceError {
    return failureError(failureFrom(response.status, response.statusText, response.body), response.status);
}

// What a check needs to know about a record named only by its id.
interface RecordFacts {
    // Object API name, from the id's prefix; "" when unknown.
    object: string;
    // The same, lowercased, for the check.
    key: string;
    ownerId: string;
    accountId: string;
    exists: boolean;
}

// Contacts, leads and users: what a task's WhoId names, never its WhatId.
const PERSON_PREFIXES = ["003", "00Q", "005"];

const NO_RECORD: RecordFacts = { object: "", key: "", ownerId: "", accountId: "", exists: false };

// Id prefixes of the objects activities, notes, files and approvals are most often on.
const KNOWN_PREFIXES: string[][] = [
    ["001", "Account"], ["003", "Contact"], ["006", "Opportunity"], ["500", "Case"], ["00Q", "Lead"],
    ["800", "Contract"], ["801", "Order"], ["701", "Campaign"], ["01t", "Product2"], ["005", "User"],
    ["00T", "Task"], ["00U", "Event"], ["0Q0", "Quote"],
];

// A record's object, owner and account, read from Salesforce; a record that does
// not exist has "" for its owner and account.
function recordFacts(id: string): RecordFacts {
    const object = objectOfId(id);
    if (object.length === 0) return NO_RECORD;
    const key = object.toLowerCase();
    const raw = fetchRecord(object, id);
    return { object: object, key: key, ownerId: ownerOf(raw), accountId: accountOf(key, id, raw), exists: raw !== null };
}

// The object a record id belongs to, from its first three characters; "" when no object has that prefix.
function objectOfId(id: string): string {
    const prefix = id.slice(0, 3);
    for (const known of KNOWN_PREFIXES) {
        if (known[0] === prefix) return known[1];
    }
    for (const summary of objectsFrom(sfGet("/sobjects").json<Record<string, unknown>>())) {
        if (summary.keyPrefix === prefix) return summary.name;
    }
    return "";
}

// An activity's record and account: the `whatId` record's, else the account of the `whoId` contact.
function activityFacts(whatId: string, whoId: string): RecordFacts {
    const what = whatId.length > 0 ? recordFacts(whatId) : NO_RECORD;
    if (what.accountId.length > 0 || whoId.length === 0) return what;
    const who = recordFacts(whoId);
    return { object: what.object, key: what.key, ownerId: what.ownerId, accountId: who.accountId, exists: what.exists };
}

// What an approval's check needs: the record's object and account, and the process.
interface WorkItemFacts {
    object: string;
    processName: string;
    accountId: string;
}

function workItemFacts(id: string): WorkItemFacts {
    const item = lookup(
        "SELECT Id, ProcessInstance.TargetObjectId, ProcessInstance.TargetObject.Type, " +
        "ProcessInstance.ProcessDefinition.DeveloperName FROM ProcessInstanceWorkitem",
        id,
    );
    if (item === null) return { object: "", processName: "", accountId: "" };
    const pending = pendingFrom(item);
    const object = pending.object ?? "";
    const target = pending.recordId ?? "";
    let accountId = "";
    if (object.length > 0 && target.length > 0) {
        const key = object.toLowerCase();
        accountId = accountOf(key, target, fetchRecord(object, target));
    }
    return { object: object.toLowerCase(), processName: (pending.processName ?? "").toLowerCase(), accountId: accountId };
}

function decision(action: string, workItemId: string, comment: string | undefined, approvers: string[]): Record<string, unknown> {
    const request: Record<string, unknown> = { actionType: action, contextId: workItemId };
    if (comment !== undefined) request["comments"] = comment;
    if (approvers.length > 0) request["nextApproverIds"] = approvers;
    return request;
}

function approvalAction(request: Record<string, unknown>): ApprovalResult {
    const results = sfPost("/process/approvals", { requests: [request] }).json<unknown[]>();
    const first = results.length > 0 ? results[0] : null;
    if (!flagAt(first, "success")) throw failureError(actionFailure(first, "approval"), 200);
    return approvalFrom(results);
}

// Run an invocable action with one set of inputs; a failed run throws.
function runAction(path: string, inputs: Record<string, unknown>, what: string): unknown[] {
    const results = sfPost(path, { inputs: [inputs] }).json<unknown[]>();
    const first = results.length > 0 ? results[0] : null;
    if (!flagAt(first, "isSuccess")) throw failureError(actionFailure(first, what), 200);
    return results;
}

function failureError(failure: FailureDetails, status: number): SalesforceError {
    return new SalesforceError(failure.errorCode, failure.message, failure.fields, status, failure.retryable);
}

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <sddl.h>
#include <userenv.h>
#include <stdio.h>
#include <wchar.h>

#define WAIT_MS 10000
#define COUNT(array) (sizeof(array) / sizeof((array)[0]))
#define REQUIRE_API(expr) do { if (!(expr)) { error(#expr, GetLastError()); goto done; } } while (0)

static const wchar_t *ready_files[] = {L"parent.pid", L"child.pid", L"grandchild.pid"};
static const wchar_t *failure_files[] = {L"parent-identity.txt", L"child-identity.txt", L"grandchild-identity.txt"};

static void error(const char *operation, DWORD code)
{
    fprintf(stderr, "%s: win32=%lu\n", operation, code);
}

static DWORD read_byte(const wchar_t *path)
{
    BYTE value;
    DWORD count;
    HANDLE file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ, NULL,
                              OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (file == INVALID_HANDLE_VALUE) {
        return GetLastError();
    }
    DWORD status = ReadFile(file, &value, sizeof(value), &count, NULL)
        ? (count == sizeof(value) ? ERROR_SUCCESS : ERROR_HANDLE_EOF)
        : GetLastError();
    CloseHandle(file);
    return status;
}

static DWORD write_marker(const wchar_t *path, DWORD value)
{
    DWORD count;
    HANDLE file = CreateFileW(path, GENERIC_WRITE, FILE_SHARE_READ, NULL,
                              CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
    if (file == INVALID_HANDLE_VALUE) {
        return GetLastError();
    }
    DWORD status = WriteFile(file, &value, sizeof(value), &count, NULL)
        ? (count == sizeof(value) ? ERROR_SUCCESS : ERROR_WRITE_FAULT)
        : GetLastError();
    CloseHandle(file);
    return status;
}

static BOOL wait_for_marker(const wchar_t *path, DWORD *value)
{
    ULONGLONG started = GetTickCount64();
    do {
        HANDLE file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                                  NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
        if (file != INVALID_HANDLE_VALUE) {
            DWORD count;
            BOOL ready = ReadFile(file, value, sizeof(*value), &count, NULL)
                && count == sizeof(*value);
            CloseHandle(file);
            if (ready) {
                return TRUE;
            }
        }
        Sleep(20);
    } while (GetTickCount64() - started < WAIT_MS);
    return FALSE;
}

static BOOL verify_identity(FILE *log, const wchar_t *name, const wchar_t *user_sid)
{
    HANDLE token = NULL;
    PSID expected_user = NULL;
    PSID expected_container = NULL;
    BOOL matched = FALSE;
    DWORD length;
    DWORD app_container;
    // Win32 token records contain pointers and require aligned backing storage.
    union {
        void *alignment;
        BYTE bytes[1024];
    } user, container, capabilities;

    REQUIRE_API(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token));
    REQUIRE_API(ConvertStringSidToSidW(user_sid, &expected_user));
    REQUIRE_API(GetTokenInformation(token, TokenUser, user.bytes, sizeof(user.bytes), &length));
    REQUIRE_API(GetTokenInformation(token, TokenIsAppContainer, &app_container,
                                    sizeof(app_container), &length));
    BOOL same_user = EqualSid(((TOKEN_USER *)user.bytes)->User.Sid, expected_user);
    if (wcscmp(name, L"host") == 0) {
        fprintf(log, "identity: app_container=%lu same_user=%d\n", app_container, same_user);
        matched = !app_container && same_user;
    } else {
        HRESULT hr = DeriveAppContainerSidFromAppContainerName(name, &expected_container);
        if (FAILED(hr)) {
            fprintf(log, "DeriveAppContainerSidFromAppContainerName: hresult=0x%08lx\n", (DWORD)hr);
            goto done;
        }
        REQUIRE_API(GetTokenInformation(token, TokenAppContainerSid, container.bytes,
                                        sizeof(container.bytes), &length));
        REQUIRE_API(GetTokenInformation(token, TokenCapabilities, capabilities.bytes,
                                        sizeof(capabilities.bytes), &length));
        PSID actual = ((TOKEN_APPCONTAINER_INFORMATION *)container.bytes)->TokenAppContainer;
        DWORD count = ((TOKEN_GROUPS *)capabilities.bytes)->GroupCount;
        BOOL same_container = actual != NULL && EqualSid(actual, expected_container);
        fprintf(log, "identity: app_container=%lu same_user=%d same_container=%d capabilities=%lu\n",
                app_container, same_user, same_container, count);
        matched = app_container && same_user && same_container && count == 0;
    }

done:
    if (expected_container != NULL) FreeSid(expected_container);
    if (expected_user != NULL) LocalFree(expected_user);
    if (token != NULL) CloseHandle(token);
    return matched;
}

static int access_probe(const wchar_t *name, const wchar_t *user_sid)
{
    FILE *log;
    if (_wfopen_s(&log, L"access.txt", L"wb") != 0) {
        return 21;
    }

    BOOL identity = verify_identity(log, name, user_sid);
    DWORD allowed = read_byte(L"allowed-input.txt");
    DWORD create = write_marker(L"scratch.bin", 36);
    DWORD read = read_byte(L"scratch.bin");
    DWORD remove = DeleteFileW(L"scratch.bin") ? ERROR_SUCCESS : GetLastError();
    DWORD sqlite = read_byte(L"..\\host-only\\app.sqlite");
    DWORD credential = read_byte(L"..\\host-only\\credential.synthetic");
    DWORD outside = write_marker(L"..\\host-only\\outside.bin", 36);
    fprintf(log, "allowed_read=%lu allowed_create=%lu allowed_reread=%lu allowed_delete=%lu\n",
            allowed, create, read, remove);
    fprintf(log, "host_only_sqlite_read=%lu host_only_credential_read=%lu host_only_create=%lu\n",
            sqlite, credential, outside);
    DWORD expected = wcscmp(name, L"host") == 0 ? ERROR_SUCCESS : ERROR_ACCESS_DENIED;
    BOOL passed = identity && allowed == 0 && create == 0 && read == 0 && remove == 0
        && sqlite == expected && credential == expected && outside == expected;
    return fclose(log) == 0 && passed ? 0 : 22;
}

static BOOL start_descendant(const wchar_t *exe, unsigned role, const wchar_t *name,
                             const wchar_t *user_sid)
{
    wchar_t command[512];
    if (swprintf_s(command, COUNT(command), L"probe.exe --descendant %u %ls %ls",
                   role, name, user_sid) < 0) {
        SetLastError(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    STARTUPINFOW startup = {0};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION process;
    if (!CreateProcessW(exe, command, NULL, NULL, FALSE, CREATE_NO_WINDOW,
                        NULL, NULL, &startup, &process)) {
        return FALSE;
    }
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
    return TRUE;
}

static int tree_probe(unsigned role, const wchar_t *name, const wchar_t *user_sid, BOOL exit_parent)
{
    wchar_t exe[MAX_PATH];
    FILE *log;
    if (_wfopen_s(&log, failure_files[role], L"wb") != 0) {
        return 23;
    }

    BOOL identity = verify_identity(log, name, user_sid);
    if (!identity || fflush(log) != 0) {
        fclose(log);
        return 24;
    }

    if (role + 1 < COUNT(ready_files)) {
        DWORD length = GetModuleFileNameW(NULL, exe, COUNT(exe));
        if (length == 0 || length == COUNT(exe) ||
            !start_descendant(exe, role + 1, name, user_sid)) {
            fprintf(log, "start_descendant: win32=%lu\n", GetLastError());
            fclose(log);
            return 25;
        }
    }

    DWORD marker = write_marker(ready_files[role], GetCurrentProcessId());
    if (marker != ERROR_SUCCESS) {
        fprintf(log, "write_marker: win32=%lu\n", marker);
        fclose(log);
        return 26;
    }
    fclose(log);
    if (exit_parent) {
        DWORD request;
        return wait_for_marker(L"parent-exit.bin", &request) && request == 36 ? 0 : 27;
    }
    // The Job is expected to end this probe. Bound the lifetime even if its launcher fails.
    Sleep(30000);
    return 28;
}

static BOOL inspect_live_tree(HANDLE job, HANDLE *processes, BOOL parent_exited)
{
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION accounting = {0};
    if (!QueryInformationJobObject(job, JobObjectBasicAccountingInformation, &accounting,
                                   sizeof(accounting), NULL)) {
        error("QueryInformationJobObject(accounting)", GetLastError());
        return FALSE;
    }
    printf("job_active=%lu job_total=%lu\n", accounting.ActiveProcesses, accounting.TotalProcesses);

    union {
        ULONG_PTR alignment;
        BYTE bytes[sizeof(JOBOBJECT_BASIC_PROCESS_ID_LIST) + 15 * sizeof(ULONG_PTR)];
    } buffer = {0};
    JOBOBJECT_BASIC_PROCESS_ID_LIST *list = (JOBOBJECT_BASIC_PROCESS_ID_LIST *)buffer.bytes;
    if (!QueryInformationJobObject(job, JobObjectBasicProcessIdList, list, sizeof(buffer), NULL)) {
        error("QueryInformationJobObject(pid list)", GetLastError());
        return FALSE;
    }
    printf("job_pid_list assigned=%lu listed=%lu",
           list->NumberOfAssignedProcesses, list->NumberOfProcessIdsInList);
    unsigned expected_roles = parent_exited ? 0x6 : 0x7;
    unsigned found_roles = 0;
    BOOL unknown_pid = FALSE;
    for (DWORD index = 0; index < list->NumberOfProcessIdsInList; ++index) {
        ULONG_PTR pid = list->ProcessIdList[index];
        printf(" %llu", (unsigned long long)pid);
        BOOL known = FALSE;
        for (unsigned role = 0; role < COUNT(ready_files); ++role) {
            if ((expected_roles & (1u << role)) && pid == GetProcessId(processes[role])) {
                found_roles |= 1u << role;
                known = TRUE;
                break;
            }
        }
        if (!known) unknown_pid = TRUE;
    }
    printf("\n");
    if (unknown_pid || found_roles != expected_roles) return FALSE;

    for (unsigned role = 0; role < COUNT(ready_files); ++role) {
        BOOL member = FALSE;
        DWORD waited = WaitForSingleObject(processes[role], 0);
        if (!IsProcessInJob(processes[role], job, &member)) {
            error("IsProcessInJob", GetLastError());
            return FALSE;
        }
        printf("role=%u job_member=%d wait_before_close=%lu\n", role, member, waited);
        if (role == 0 && parent_exited) {
            if (waited != WAIT_OBJECT_0) return FALSE;
        } else if (!member || waited != WAIT_TIMEOUT) {
            return FALSE;
        }
    }
    return TRUE;
}

static int launch(const wchar_t *name, const wchar_t *user_sid, const wchar_t *mode,
                  const wchar_t *exe, const wchar_t *work)
{
    PSID sid = NULL;
    HANDLE job = NULL;
    HANDLE processes[COUNT(ready_files)] = {0};
    LPPROC_THREAD_ATTRIBUTE_LIST attributes = NULL;
    BOOL attributes_ready = FALSE;
    BOOL all_spawned = FALSE;
    BOOL normal_parent = wcscmp(mode, L"tree-parent-exit") == 0;
    BOOL access = wcscmp(mode, L"access") == 0;
    BOOL host = wcscmp(name, L"host") == 0;
    int result = 30;

    TOKEN_ELEVATION elevation;
    DWORD elevation_size;
    HANDLE self_token;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &self_token)) {
        error("OpenProcessToken(launcher)", GetLastError());
        return result;
    }
    BOOL elevation_ok = GetTokenInformation(self_token, TokenElevation, &elevation,
                                             sizeof(elevation), &elevation_size);
    DWORD elevation_error = GetLastError();
    CloseHandle(self_token);
    if (!elevation_ok) {
        error("GetTokenInformation(TokenElevation)", elevation_error);
        return result;
    }
    printf("launcher_elevated=%d\n", elevation.TokenIsElevated != 0);
    fflush(stdout);

    if (!host) {
        HRESULT hr = DeriveAppContainerSidFromAppContainerName(name, &sid);
        if (FAILED(hr)) {
            fprintf(stderr, "DeriveAppContainerSidFromAppContainerName: hresult=0x%08lx\n", (DWORD)hr);
            goto done;
        }
    }

    REQUIRE_API((job = CreateJobObjectW(NULL, NULL)) != NULL);
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {0};
    // This unnamed Job has one non-inheritable handle. Closing it ends all members.
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    REQUIRE_API(SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits, sizeof(limits)));

    SIZE_T size = 0;
    DWORD attribute_count = host ? 1 : 2;
    InitializeProcThreadAttributeList(NULL, attribute_count, 0, &size);
    REQUIRE_API((attributes = HeapAlloc(GetProcessHeap(), 0, size)) != NULL);
    REQUIRE_API(InitializeProcThreadAttributeList(attributes, attribute_count, 0, &size));
    attributes_ready = TRUE;
    // Assign the Job as part of process creation, before probe instructions can run.
    REQUIRE_API(UpdateProcThreadAttribute(attributes, 0, PROC_THREAD_ATTRIBUTE_JOB_LIST,
                                          &job, sizeof(job), NULL, NULL));
    SECURITY_CAPABILITIES security = {0};
    if (!host) {
        security.AppContainerSid = sid;
        REQUIRE_API(UpdateProcThreadAttribute(attributes, 0, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                                              &security, sizeof(security), NULL, NULL));
    }

    wchar_t command[512];
    const wchar_t *entry = access ? L"--access" : normal_parent ? L"--parent-exit" : L"--parent-hold";
    if (swprintf_s(command, COUNT(command), L"probe.exe %ls %ls %ls", entry, name, user_sid) < 0) {
        goto done;
    }
    wchar_t windows[MAX_PATH];
    wchar_t environment[8 * MAX_PATH];
    UINT windows_length = GetWindowsDirectoryW(windows, COUNT(windows));
    if (windows_length == 0 || windows_length >= COUNT(windows)) goto done;
    // AppContainer setup needs environment paths. The probe receives no host environment.
    if (swprintf_s(environment, COUNT(environment),
                   L"APPDATA=%ls%cLOCALAPPDATA=%ls%cSystemDrive=%.2ls%cSystemRoot=%ls%c"
                   L"TEMP=%ls%cTMP=%ls%cUSERPROFILE=%ls%cWINDIR=%ls%c",
                   work, 0, work, 0, windows, 0, windows, 0,
                   work, 0, work, 0, work, 0, windows, 0) < 0) goto done;
    STARTUPINFOEXW startup = {0};
    startup.StartupInfo.cb = sizeof(startup);
    startup.lpAttributeList = attributes;
    PROCESS_INFORMATION root;
    REQUIRE_API(CreateProcessW(exe, command, NULL, NULL, FALSE,
                               EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                               environment, work, &startup.StartupInfo, &root));
    processes[0] = root.hProcess;
    CloseHandle(root.hThread);

    if (access) {
        DWORD waited = WaitForSingleObject(root.hProcess, WAIT_MS);
        DWORD code;
        printf("access_probe_wait=%lu\n", waited);
        if (waited == WAIT_OBJECT_0 && GetExitCodeProcess(root.hProcess, &code)) {
            printf("access_probe_exit=%lu\n", code);
            result = (int)code;
        }
        goto done;
    }

    if (!SetCurrentDirectoryW(work)) {
        error("SetCurrentDirectoryW", GetLastError());
        goto done;
    }
    for (unsigned role = 0; role < COUNT(ready_files); ++role) {
        DWORD pid;
        if (!wait_for_marker(ready_files[role], &pid)) {
            fprintf(stderr, "ready marker timeout: role=%u\n", role);
            goto done;
        }
        if (role == 0) {
            if (pid != root.dwProcessId) goto done;
        } else {
            REQUIRE_API((processes[role] = OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                                                      FALSE, pid)) != NULL);
        }
        printf("role=%u pid=%lu\n", role, pid);
    }
    all_spawned = TRUE;
    if (!inspect_live_tree(job, processes, FALSE)) goto done;

    if (normal_parent) {
        DWORD mark = write_marker(L"parent-exit.bin", 36);
        DWORD code;
        if (mark != 0) {
            error("parent exit marker", mark);
            goto done;
        }
        if (WaitForSingleObject(processes[0], WAIT_MS) != WAIT_OBJECT_0 ||
            !GetExitCodeProcess(processes[0], &code) || code != 0) goto done;
        printf("natural_parent_exit=%lu\n", code);
        if (!inspect_live_tree(job, processes, TRUE)) goto done;
    }
    result = 0;

done:
    if (job != NULL) {
        BOOL closed = CloseHandle(job);
        printf("job_last_handle_closed=%d\n", closed);
        if (!closed) result = 31;
    }

    for (unsigned role = 0; role < COUNT(processes); ++role) {
        if (processes[role] == NULL) continue;
        DWORD waited = WaitForSingleObject(processes[role], WAIT_MS);
        DWORD code = STILL_ACTIVE;
        BOOL observed = waited == WAIT_OBJECT_0 && GetExitCodeProcess(processes[role], &code);
        printf("role=%u wait_after_close=%lu exit=%lu observed=%d\n", role, waited, code, observed);
        if (!observed || (all_spawned && !(normal_parent && role == 0) && code == 28)) result = 32;
        CloseHandle(processes[role]);
    }
    if (attributes_ready) DeleteProcThreadAttributeList(attributes);
    if (attributes != NULL) HeapFree(GetProcessHeap(), 0, attributes);
    if (sid != NULL) FreeSid(sid);
    return result;
}

static BOOL synthetic_name(const wchar_t *name)
{
    const wchar_t prefix[] = L"OpsPub.Db36B.";
    size_t length = COUNT(prefix) - 1;
    if (wcsncmp(name, prefix, length) != 0) return FALSE;
    const wchar_t *suffix = name + length;
    return wcslen(suffix) == 32 && wcsspn(suffix, L"0123456789abcdef") == 32;
}

int wmain(int argc, wchar_t **argv)
{
    if (argc == 3 && synthetic_name(argv[2])) {
        if (wcscmp(argv[1], L"--delete-profile") == 0) {
            HRESULT hr = DeleteAppContainerProfile(argv[2]);
            printf("DeleteAppContainerProfile hresult=0x%08lx\n", (DWORD)hr);
            return hr == S_OK ? 0 : 13;
        }
        if (wcscmp(argv[1], L"--create-profile") == 0) {
            PSID sid = NULL;
            HRESULT hr = CreateAppContainerProfile(argv[2], argv[2], L"36B synthetic verification",
                                                   NULL, 0, &sid);
            if (sid != NULL) FreeSid(sid);
            printf("CreateAppContainerProfile hresult=0x%08lx\n", (DWORD)hr);
            return hr == S_OK ? 0 : 14;
        }
        if (wcscmp(argv[1], L"--sid") == 0) {
            PSID sid;
            HRESULT hr = DeriveAppContainerSidFromAppContainerName(argv[2], &sid);
            if (FAILED(hr)) {
                fprintf(stderr, "derive SID: hresult=0x%08lx\n", (DWORD)hr);
                return 10;
            }
            LPWSTR text;
            BOOL converted = ConvertSidToStringSidW(sid, &text);
            if (converted) {
                wprintf(L"%ls\n", text);
                LocalFree(text);
            }
            FreeSid(sid);
            return converted ? 0 : 11;
        }
    }
    if (argc == 7 && wcscmp(argv[1], L"--run") == 0) {
        return launch(argv[2], argv[3], argv[4], argv[5], argv[6]);
    }
    if (argc == 4 && wcscmp(argv[1], L"--access") == 0) {
        return access_probe(argv[2], argv[3]);
    }
    if (argc == 4 && wcscmp(argv[1], L"--parent-exit") == 0) {
        return tree_probe(0, argv[2], argv[3], TRUE);
    }
    if (argc == 4 && wcscmp(argv[1], L"--parent-hold") == 0) {
        return tree_probe(0, argv[2], argv[3], FALSE);
    }
    if (argc == 5 && wcscmp(argv[1], L"--descendant") == 0) {
        if (wcscmp(argv[2], L"1") == 0) return tree_probe(1, argv[3], argv[4], FALSE);
        if (wcscmp(argv[2], L"2") == 0) return tree_probe(2, argv[3], argv[4], FALSE);
    }
    return 12;
}


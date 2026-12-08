use crate::comments::{
    get_comments, identify_not_ignored_file, identify_supported_file,
    identify_todo_comment,
};
use crate::git::{
    get_file_by_commit, get_files_list, get_history, get_last_commit_hash,
    get_modified_files, GitBatchReader,
};
use crate::types::TodoHistory;
use crate::utils::{add_missing_days, remove_duplicate_dates, to_str_refs};
use indicatif::{ProgressBar, ProgressStyle};
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;
use tokio::sync::Mutex;

pub async fn collect_todo_history(
    months: u32,
    ignores: &[String],
    include_keywords: &[String],
    exclude_keywords: &[String],
    todo_counts: Arc<Mutex<HashMap<String, usize>>>,
) -> Vec<TodoHistory> {
    let mut todo_history_data: Vec<TodoHistory> = Vec::new();

    let include_keywords_refs = to_str_refs(include_keywords);
    let exclude_keywords_refs = to_str_refs(exclude_keywords);

    let mut history: Vec<(String, String)> = get_history(Some(months)).await;
    history = remove_duplicate_dates(history);

    if history.len() > 1 {
        history.remove(0);
    }

    let history_len = history.len();

    let progress_bar = ProgressBar::new(history_len as u64);

    let progress_style = ProgressStyle::default_bar()
        .template("{bar:40.cyan/blue} {pos}/{len} ({percent}%)")
        .expect("Failed to create progress bar template")
        .progress_chars("▇▇ ");
    progress_bar.set_style(progress_style);

    let mut previous_commit_hash: Option<String> = get_last_commit_hash().await;
    let mut batch_reader = None;
    if history_len > 0 {
        batch_reader = match GitBatchReader::new() {
            Ok(reader) => Some(reader),
            Err(error) => {
                eprintln!(
                    "Warning: Cannot start Git batch reader; using git show: {}",
                    error
                );
                None
            }
        };
    }

    for (commit_hash, date) in history.iter() {
        progress_bar.inc(1);

        let _ = io::stdout().flush();

        // get_files_list is only needed when previous_commit_hash is None
        // (i.e. the first iteration, where we get all files in the commit)
        let supported_files: Vec<_> =
            if let Some(prev_hash) = &previous_commit_hash {
                // Common path: derive modified files from git diff, no get_files_list needed
                get_modified_files(prev_hash, commit_hash)
                    .await
                    .into_iter()
                    .filter(|file| {
                        identify_not_ignored_file(file, ignores)
                            && identify_supported_file(file)
                    })
                    .collect::<Vec<_>>()
            } else {
                // First iteration: need to get all files in this commit
                match get_files_list(Some(commit_hash.as_str())).await {
                    Ok(files_list) => files_list
                        .into_iter()
                        .filter(|file| {
                            identify_not_ignored_file(file, ignores)
                                && identify_supported_file(file)
                        })
                        .collect(),
                    Err(e) => {
                        eprintln!(
                            "Warning: Failed to get files for commit {}: {}",
                            commit_hash, e
                        );
                        continue;
                    }
                }
            };

        for file_path in &supported_files {
            let file_content_result =
                read_history_file(&mut batch_reader, commit_hash, file_path)
                    .await;

            match file_content_result {
                Ok(Some(file_content)) => {
                    let comments = get_comments(&file_content, file_path);

                    let todos: Vec<_> = comments
                        .into_iter()
                        .filter(|comment| {
                            identify_todo_comment(
                                &comment.text,
                                Some(&include_keywords_refs),
                                Some(&exclude_keywords_refs),
                            )
                            .is_some()
                        })
                        .collect();

                    let new_count = todos.len();

                    {
                        let mut counts = todo_counts.lock().await;
                        if new_count > 0 {
                            counts.insert(file_path.clone(), new_count);
                        } else {
                            counts.remove(file_path);
                        }
                    }
                }
                Ok(None) | Err(_) => {
                    let mut counts = todo_counts.lock().await;
                    counts.remove(file_path);
                }
            };
        }

        let counts = todo_counts.lock().await;
        let total_todo_count: usize = counts.values().sum();
        drop(counts);

        todo_history_data.push(TodoHistory {
            date: date.clone(),
            count: total_todo_count,
        });

        previous_commit_hash = Some(commit_hash.clone());
    }

    if let Some(reader) = batch_reader {
        if let Err(error) = reader.close().await {
            eprintln!("Warning: Failed to close Git batch reader: {}", error);
        }
    }

    progress_bar.finish_with_message("All commits processed!");

    let current_total = {
        let counts = todo_counts.lock().await;
        counts.values().sum()
    };

    todo_history_data =
        add_missing_days(todo_history_data, months, current_total);

    todo_history_data
}

async fn read_history_file(
    batch_reader: &mut Option<GitBatchReader>,
    commit: &str,
    path: &str,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    if let Some(reader) = batch_reader {
        match reader.read_file(commit, path).await {
            Ok(content) => return Ok(content),
            Err(error) => {
                // After an error the protocol may be out of sync. Drop (and
                // kill) this child and use the original reader from now on,
                // including on Git versions that do not support -Z.
                eprintln!(
                    "Warning: Git batch reader failed; using git show: {}",
                    error
                );
                *batch_reader = None;
            }
        }
    }

    get_file_by_commit(commit, path).await.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use tokio::process::Command;

    #[tokio::test]
    async fn keeps_the_batch_reader_for_paths_without_text() {
        let mut reader = Some(GitBatchReader::new().unwrap());
        // A tree is not a file: there is no text, but no error either.
        assert_eq!(
            read_history_file(&mut reader, "HEAD", "src").await.unwrap(),
            None
        );
        assert!(reader.is_some());

        let expected = get_file_by_commit("HEAD", "Cargo.toml").await.unwrap();
        assert_eq!(
            read_history_file(&mut reader, "HEAD", "Cargo.toml")
                .await
                .unwrap(),
            Some(expected)
        );
        assert!(reader.is_some());
    }

    #[tokio::test]
    async fn falls_back_to_git_show_after_a_batch_error() {
        // Git exits on the unknown option, as a Git without `cat-file -Z`
        // does, so the batch read fails.
        let mut command = Command::new("git");
        command
            .arg("--todoctor-unknown-option")
            .stderr(Stdio::null());
        let mut reader = Some(GitBatchReader::spawn(command).unwrap());

        let expected = get_file_by_commit("HEAD", "Cargo.toml").await.unwrap();
        // The first read fails over to `git show`, the next ones use it.
        for _ in 0..2 {
            assert_eq!(
                read_history_file(&mut reader, "HEAD", "Cargo.toml")
                    .await
                    .unwrap(),
                Some(expected.clone())
            );
            assert!(reader.is_none());
        }
    }
}

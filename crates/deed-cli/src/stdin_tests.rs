use super::lines_of_input;

#[test]
fn one_newline_is_one_empty_line_and_empty_input_is_none() {
    assert_eq!(lines_of_input(""), Vec::<String>::new());
    assert_eq!(lines_of_input("\n"), vec![String::new()]);
    assert_eq!(lines_of_input("\n\n"), vec![String::new(), String::new()]);
    assert_eq!(lines_of_input("a\n"), vec!["a"]);
    assert_eq!(lines_of_input("a\n\n"), vec!["a", ""]);
    assert_eq!(lines_of_input("a\r\nb\r\n"), vec!["a", "b"]);
}

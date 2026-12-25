class Program
{
    private static string s_goo;
    private static string Goo => s_goo.GetType() ?? (s_goo.GetType() = new string('c', 42));
}
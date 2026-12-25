class Program
{
    private string goo;
    private string Goo => this.goo ??= new string('c', 42);
}
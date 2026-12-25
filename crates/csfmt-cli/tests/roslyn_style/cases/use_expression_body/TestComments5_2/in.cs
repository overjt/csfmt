class C
{
    int Bar() => 0;

    int Goo()
    {
        return Bar(); // Comment
    }
}
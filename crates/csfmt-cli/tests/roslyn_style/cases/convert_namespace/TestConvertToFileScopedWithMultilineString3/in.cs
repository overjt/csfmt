namespace N
{
    class C
    {
        void M()
        {
            System.Console.WriteLine($@"
    a
        b
            c{
                1 + 1
             }d
                    e
                        ");
        }
    }
}